//! Bindings that somebody wrote before this host existed. The adapter that their callers use
//! makes each request, and what the operation gets is the input that was given.
mod support;
use http::{Method, Request, StatusCode, header};
use openbindings::{ConformantDocument, JsonLimits, JsonValue};
use openbindings_invocation::Context;
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{
    At, Exposures, Found, Loss, Mount, Mounts, Place, Refused, Set, Target, clashes, reassigned,
};
use serde_json::{Value, json};
use support::*;

const EDITIONS: [(&str, &str); 2] = [("3.1.2", KIND_31), ("3.2.1", KIND_32)];

/// One operation `use`, bound as `picked` to the only operation of its source.
fn bound(edition: (&str, &str), method: &str, path: &str, target: Value, input: Value) -> Value {
    let (version, kind) = edition;
    let mut data = json!({"path":path,"method":method});
    if !input.is_null() {
        data["input"] = input;
    }
    json!({"openbindings":"0.2.0",
        "operations":{"use":{}},
        "sources":{"api":{"kind":kind,"data":{"document":{
            "openapi":version,"info":{"title":"Shop","version":"1"},
            "servers":[{"url":"https://shop.example/shop"}],
            "paths":{(path):{(method):target}}
        }}}},
        "bindings":{"picked":{"operation":"use","source":"api","data":data}}})
}
fn api(raw: &mut Value) -> &mut Value {
    &mut raw["sources"]["api"]["data"]["document"]
}
fn parameter(name: &str, at: &str, schema: Value) -> Value {
    json!({"name":name,"in":at,"schema":schema})
}
fn required(mut parameter: Value) -> Value {
    parameter["required"] = true.into();
    parameter
}
fn done() -> Value {
    json!({"204":{"description":"Done"}})
}
/// An operation with these parameters and no body.
fn plain(parameters: Value) -> Value {
    json!({"parameters":parameters,"responses":done()})
}
fn text() -> Value {
    json!({"type":"string"})
}
fn mount(raw: &Value, how: Mount) -> Mounts {
    Mounts::new(&conformant(raw), [how]).unwrap_or_else(|why| panic!("{why:?}"))
}
fn picked() -> Mount {
    Mount::binding("picked")
}
fn refused(raw: &Value, how: Mount) -> String {
    reasons(Mounts::new(&conformant(raw), [how]))
}
fn noted(mounts: &Mounts, parts: &[&str]) -> bool {
    let has = |note: &String| parts.iter().all(|part| note.contains(part));
    mounts.notes().iter().any(has)
}
/// What the operation gets where a caller gives this input.
async fn travels(raw: &Value, how: Mount, input: Option<&str>) -> Result<Option<String>, String> {
    let host = Host::mounted(mount(raw, how), Gives::One(None));
    let seen = call_with(&host, &conformant(raw), "picked", input, None).await;
    let reached = host.reached.lock().unwrap().pop();
    match reached {
        Some((_, got)) => {
            assert_eq!(seen.error, None);
            Ok(got.map(|it| it.text().into_owned()))
        }
        None => Err(seen.error.unwrap()),
    }
}
/// A request that no caller of the binding makes.
fn by_hand(
    mounts: &Mounts,
    request: http::request::Builder,
    body: &[u8],
) -> Result<Option<String>, Refused> {
    let (parts, ()) = request.body(()).unwrap().into_parts();
    let path = parts.uri.path().strip_prefix(MOUNT).unwrap().to_owned();
    let one = mounts.find(&parts.method, &path).one().unwrap();
    let read = one.decode(&parts, &path, body, JsonLimits::default());
    Ok(read?.map(|it| it.text().into_owned()))
}
fn bad(answer: Result<Option<String>, Refused>, at: At, name: &str) {
    let why = answer.unwrap_err();
    assert_eq!((why.status, why.at), (StatusCode::BAD_REQUEST, at), "{why}");
    assert!(why.message.contains(name), "{why}");
    assert!(!why.message.contains("SECRET"), "{why}");
}

#[tokio::test]
async fn an_optional_parameter_that_is_not_mapped_is_refused_or_named_and_never_dropped() {
    for edition in EDITIONS {
        for (at, request) in [
            ("query", Request::get("/shop/orders?tag=a&limit=SECRET")),
            (
                "header",
                Request::get("/shop/orders?tag=a").header("Limit", "SECRET"),
            ),
            (
                "cookie",
                Request::get("/shop/orders?tag=a").header(header::COOKIE, "x=1; limit=SECRET"),
            ),
        ] {
            let target = plain(json!([
                required(parameter("tag", "query", text())),
                parameter("limit", at, text())
            ]));
            let map = json!({"query":{"tag":"tag"}});
            let mut raw = bound(edition, "get", "/orders", target, map);
            raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
            let why = refused(&raw, picked());
            for part in ["use: ", &format!("limit in the {at}"), "Loss::Parameters"] {
                assert!(why.contains(part), "{why}");
            }
            let how = || picked().accept(Loss::Parameters);
            let mounts = mount(&raw, how());
            assert!(noted(&mounts, &["accepted", &format!("limit in the {at}")]));
            let sent = travels(&raw, how(), Some(r#"{"tag":"a"}"#)).await;
            assert_eq!(sent.unwrap().unwrap(), r#"{"tag":"a"}"#);
            let place = match at {
                "query" => At::Query,
                "header" => At::Header,
                _ => At::Cookie,
            };
            bad(by_hand(&mounts, request, b""), place, "limit");

            // Nobody can call it without the parameter, so no acceptance helps.
            api(&mut raw)["paths"]["/orders"]["get"]["parameters"][1]["required"] = true.into();
            let why = refused(&raw, how());
            assert!(why.contains("requires limit in the"), "{why}");
        }
    }
}

#[test]
fn a_body_that_is_not_mapped_is_refused_or_named() {
    for edition in EDITIONS {
        let target = json!({"requestBody":{"content":{"application/json":{}}},"responses":done()});
        let mut raw = bound(edition, "post", "/jobs", target, json!({}));
        raw["operations"]["use"]["input"] = false.into();
        assert!(refused(&raw, picked()).contains("Loss::Parameters"));
        let mounts = mount(&raw, picked().accept(Loss::Parameters));
        assert!(noted(&mounts, &["accepted", "a body"]));
        let ask = || Request::post("/shop/jobs");
        assert_eq!(by_hand(&mounts, ask(), b"").unwrap(), None);
        let json = ask().header(header::CONTENT_TYPE, "application/json");
        bad(by_hand(&mounts, json, b"\"SECRET\""), At::Body, "body");
        api(&mut raw)["paths"]["/jobs"]["post"]["requestBody"]["required"] = true.into();
        let why = refused(&raw, picked().accept(Loss::Parameters));
        assert!(why.contains("requires a body"), "{why}");
    }
}

#[test]
fn fields_that_the_callers_http_sends_itself_do_not_refuse_a_request() {
    for edition in EDITIONS {
        let names = ["Accept", "Authorization", "Accept-Encoding", "User-Agent"];
        let all = names.map(|name| parameter(name, "header", text()));
        let mut raw = bound(edition, "get", "/a", plain(json!(all)), json!({}));
        raw["operations"]["use"]["input"] = false.into();
        let mounts = mount(&raw, picked());
        for name in ["Accept-Encoding", "User-Agent"] {
            assert!(noted(&mounts, &[name, "not read"]), "{:?}", mounts.notes());
        }
        let mut ask = Request::get("/shop/a");
        for name in names {
            ask = ask.header(name, "x");
        }
        assert_eq!(by_hand(&mounts, ask, b"").unwrap(), None);
    }
}

#[tokio::test]
async fn a_constant_is_checked_and_is_no_part_of_the_input() {
    for edition in EDITIONS {
        for (constant, schema, sent, others) in [
            (
                json!(2),
                json!({"type":"integer"}),
                "v=2",
                ["v=3", "v=2&v=2", ""],
            ),
            (json!("2"), text(), "v=2", ["v=02", "v=", "v"]),
            (
                json!(true),
                json!({"type":"boolean"}),
                "v=true",
                ["v=false", "v=1", "V=true"],
            ),
            (
                json!(["a", "b"]),
                json!({"type":"array","items":text()}),
                "v=a&v=b",
                ["v=b&v=a", "v=a", "v=a&v=b&v=b"],
            ),
        ] {
            let target = plain(json!([
                parameter("v", "query", schema),
                required(parameter("tag", "query", text()))
            ]));
            let map = json!({"query":{"v":{"const":constant},"tag":"tag"}});
            let mut raw = bound(edition, "get", "/orders", target, map);
            raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
            let given = r#"{"tag":"a"}"#;
            let got = travels(&raw, picked(), Some(given)).await;
            assert_eq!(got.unwrap().unwrap(), given);
            let host = Host::mounted(mount(&raw, picked()), Gives::One(None));
            let serve = |query: &str| {
                let ask = Request::get(format!("/shop/orders?tag=a&{query}"));
                host.serve(ask.body(vec![]).unwrap()).0.status()
            };
            assert_eq!(serve(sent), StatusCode::NO_CONTENT);
            assert_eq!(host.reached.lock().unwrap().len(), 1);
            for other in others {
                assert_eq!(serve(other), StatusCode::BAD_REQUEST, "{other}");
            }
            assert_eq!(host.reached.lock().unwrap().len(), 1);
            let mounts = mount(&raw, picked());
            let ask = Request::get("/shop/orders?tag=a&v=SECRET");
            bad(by_hand(&mounts, ask, b""), At::Query, "v in the query");
        }
    }
}

#[tokio::test]
async fn constants_stand_in_the_path_a_header_and_the_body_too() {
    for edition in EDITIONS {
        let target = json!({
            "parameters":[
                required(parameter("shop", "path", text())),
                parameter("X-Mode", "header", text()),
                parameter("none", "query", text())
            ],
            "requestBody":{"required":true,"content":{"application/json":{}}},
            "responses":done()
        });
        let map = json!({
            "path":{"shop":{"const":"main"}},
            "header":{"X-Mode":{"const":"fast"}},
            // The adapter sends nothing for it.
            "query":{"none":{"const":null}},
            "body":{"const":{"a":[1.0,{"b":null}]}}
        });
        let mut raw = bound(edition, "post", "/{shop}/runs", target, map);
        raw["operations"]["use"]["input"] = false.into();
        assert_eq!(travels(&raw, picked(), None).await, Ok(None));
        let mounts = mount(&raw, picked());
        let ask = |path: &str, mode: &str| {
            Request::post(format!("/shop{path}"))
                .header("x-mode", mode)
                .header(header::CONTENT_TYPE, "application/json")
        };
        let body = br#"{ "a": [1, {"b": null}] }"#;
        let good = by_hand(&mounts, ask("/main/runs", "fast"), body);
        assert_eq!(good.unwrap(), None);
        for (path, mode, body, at, name) in [
            ("/other/runs", "fast", body.as_slice(), At::Path, "shop"),
            ("/main/runs", "slow", body, At::Header, "X-Mode"),
            ("/main/runs", "fast", br#"{"a":[1,{}]}"#, At::Body, "body"),
            ("/main/runs", "fast", b"", At::Body, "body"),
            ("/main/runs?none=SECRET", "fast", body, At::Query, "none"),
        ] {
            bad(by_hand(&mounts, ask(path, mode), body), at, name);
        }
    }
}

#[test]
fn a_constant_that_no_text_holds_is_refused_by_name() {
    for edition in EDITIONS {
        for (constant, needed, why) in [
            (json!({"a":[1]}), false, "a constant there is"),
            (json!(["a", 1]), false, "a constant there is"),
            (json!(["a", null]), false, "a constant there is"),
            (json!([]), true, "sent as nothing"),
        ] {
            let mut one = parameter("v", "query", json!({}));
            one["required"] = needed.into();
            let map = json!({"query":{"v":{"const":constant}}});
            let mut raw = bound(edition, "get", "/a", plain(json!([one])), map);
            raw["operations"]["use"]["input"] = false.into();
            let said = refused(&raw, picked());
            assert!(
                said.contains("v in the query") && said.contains(why),
                "{said}"
            );
        }
    }
}

#[tokio::test]
async fn one_member_at_two_places_has_to_agree_with_itself() {
    for edition in EDITIONS {
        let target = json!({
            "parameters":[
                required(parameter("id", "path", text())),
                parameter("X-Id", "header", text())
            ],
            "requestBody":{"content":{"application/json":{"schema":text()}}},
            "responses":done()
        });
        let map = json!({"path":{"id":"id"},"header":{"X-Id":"id"},"body":"id"});
        let mut raw = bound(edition, "put", "/orders/{id}", target, map);
        raw["operations"]["use"]["input"] = object(json!({"id":text()}), &["id"]);
        let given = r#"{"id":"7"}"#;
        let got = travels(&raw, picked(), Some(given)).await;
        assert_eq!(got.unwrap().unwrap(), given);
        let mounts = mount(&raw, picked());
        let ask = |field: Option<&str>| {
            let ask =
                Request::put("/shop/orders/7").header(header::CONTENT_TYPE, "application/json");
            match field {
                Some(text) => ask.header("X-Id", text),
                None => ask,
            }
        };
        let good = by_hand(&mounts, ask(Some("7")), b"\"7\"").unwrap();
        assert_eq!(good.unwrap(), given);
        let other = "does not agree with id in the path";
        let (header, whole) = ("X-Id in the header", "the body");
        let sent = b"\"7\"".as_slice();
        // The input needs `id`, and callers send it at each of the three.
        for (field, body, at, place, end) in [
            (Some("SECRET"), sent, At::Header, header, other),
            (None, sent, At::Header, header, "is missing"),
            (Some("7"), b"\"SECRET\"", At::Body, whole, other),
            (Some("7"), b"", At::Body, whole, "is missing"),
        ] {
            let answer = by_hand(&mounts, ask(field), body);
            let why = answer.as_ref().unwrap_err().to_string();
            assert!(why.ends_with(end), "{why}");
            bad(answer, at, place);
        }
    }
}

/// `required` of a Request Body Object is false where the source does not state it.
#[test]
fn a_body_that_only_the_operation_needs_is_named() {
    for edition in EDITIONS {
        for (stated, asks, least, needs) in [
            (None, vec!["id", "a"], 0, Some("needs a, so")),
            (
                Some(false),
                vec!["id", "a", "b"],
                0,
                Some("needs a and b, so"),
            ),
            (None, vec!["id"], 2, Some("needs a member in it, so")),
            (Some(true), vec!["id", "a"], 0, None),
            (None, vec!["id"], 0, None),
        ] {
            let mut target = json!({
                "parameters":[required(parameter("id", "path", text()))],
                "requestBody":{"content":{"application/json":{"schema":{"type":"object"}}}},
                "responses":done()
            });
            if let Some(stated) = stated {
                target["requestBody"]["required"] = stated.into();
            }
            let map = json!({"path":{"id":"id"},"body":"*"});
            let mut raw = bound(edition, "put", "/orders/{id}", target, map);
            let mut input = object(json!({"id":text(),"a":text(),"b":text()}), &asks);
            input["minProperties"] = least.into();
            raw["operations"]["use"]["input"] = input;
            let mounts = mount(&raw, picked());
            let named = noted(&mounts, &["leave out the body", needs.unwrap_or_default()]);
            assert_eq!(named, needs.is_some(), "{asks:?} {:?}", mounts.notes());
            let got = by_hand(&mounts, Request::put("/shop/orders/7"), b"");
            if needs.is_some() || stated == Some(true) {
                bad(got, At::Body, "the body is missing");
            } else {
                assert_eq!(got.unwrap().unwrap(), r#"{"id":"7"}"#);
            }
        }
    }
}

/// A parameter says an empty list by saying nothing, and a body says it.
#[tokio::test]
async fn two_places_that_say_an_empty_value_differently_still_agree() {
    for edition in EDITIONS {
        let list = json!({"type":["array","null"],"items":text()});
        let target = json!({
            "parameters":[parameter("tag", "query", list.clone())],
            "requestBody":{"content":{"application/json":{"schema":list}}},
            "responses":done()
        });
        let map = json!({"query":{"tag":"tags"},"body":"tags"});
        let mut raw = bound(edition, "post", "/tags", target, map);
        raw["operations"]["use"]["input"] = object(json!({"tags":list}), &[]);
        for given in [
            r#"{"tags":[]}"#,
            r#"{"tags":null}"#,
            r#"{"tags":["a","b"]}"#,
        ] {
            let how = picked().accept(Loss::Blank).accept(Loss::NoInput);
            let got = travels(&raw, how, Some(given)).await;
            assert_eq!(got.unwrap().unwrap(), given);
        }
    }
}

#[tokio::test]
async fn an_absent_input_is_the_native_request() {
    for edition in EDITIONS {
        for identity in [Value::Null, json!(" $ ")] {
            let target = json!({
                "parameters":[
                    required(parameter("id", "path", text())),
                    parameter("limit", "query", json!({"type":"integer"})),
                    parameter("X-Trace", "header", text())
                ],
                "requestBody":{"content":{"application/json":{}}},
                "responses":done()
            });
            let mut raw = bound(edition, "post", "/orders/{id}", target, identity);
            raw["operations"]["use"]["input"] = object(
                json!({
                    "path":object(json!({"id":text()}), &["id"]),
                    "query":object(json!({"limit":{"type":"integer"}}), &[]),
                    // A header name has no case, and the input keeps its own.
                    "header":object(json!({"x-trace":text()}), &[]),
                    "body":{}
                }),
                &["path", "query"],
            );
            for given in [
                r#"{"path":{"id":"a/b"},"query":{}}"#,
                r#"{"body":{"n":9007199254740993},"path":{"id":"7"},"query":{"limit":5}}"#,
                r#"{"body":null,"header":{"x-trace":"t"},"path":{"id":"7"},"query":{}}"#,
            ] {
                let got = travels(&raw, picked(), Some(given)).await;
                let got: Value = serde_json::from_str(&got.unwrap().unwrap()).unwrap();
                assert_eq!(got, serde_json::from_str::<Value>(given).unwrap());
            }
            // Both are sent alike, and the author is told.
            let empty = r#"{"header":{},"path":{"id":"7"},"query":{}}"#;
            let got = travels(&raw, picked(), Some(empty)).await;
            assert_eq!(got.unwrap().unwrap(), r#"{"path":{"id":"7"},"query":{}}"#);
            let mounts = mount(&raw, picked());
            assert!(noted(&mounts, &["empty header", "left out"]));
            assert!(!noted(&mounts, &["empty query"]));

            // What the operation does not name is not mapped.
            let mut fewer = raw.clone();
            let input = &mut fewer["operations"]["use"]["input"];
            input["properties"]["query"]["properties"] = json!({});
            let why = refused(&fewer, picked());
            assert!(why.contains("limit in the query") && why.contains("Loss::Parameters"));
            // What the source does not declare cannot be sent.
            let mut more = raw.clone();
            let query = &mut more["operations"]["use"]["input"]["properties"]["query"];
            query["properties"]["page"] = text();
            let why = refused(&more, picked());
            assert!(why.contains("callers cannot give query.page"), "{why}");
            let query = &mut more["operations"]["use"]["input"]["properties"]["query"];
            query["required"] = json!(["page"]);
            let why = refused(&more, picked().accept(Loss::Members));
            assert!(why.contains("it needs query.page"), "{why}");
        }
    }
}

#[tokio::test]
async fn a_native_request_that_asks_for_nothing_keeps_the_question_of_no_input() {
    for edition in EDITIONS {
        let target = plain(json!([parameter("limit", "query", text())]));
        let mut raw = bound(edition, "get", "/orders", target, Value::Null);
        raw["operations"]["use"]["input"] =
            object(json!({"query":object(json!({"limit":text()}), &[])}), &[]);
        assert!(refused(&raw, picked()).contains("Loss::NoInput"));
        for (given, got) in [
            (
                Some(r#"{"query":{"limit":"1"}}"#),
                r#"{"query":{"limit":"1"}}"#,
            ),
            (Some("{}"), "{}"),
            (None, "{}"),
        ] {
            let how = picked().accept(Loss::NoInput);
            let found = travels(&raw, how, given).await.unwrap().unwrap();
            assert_eq!(found, got);
        }
        raw["operations"]["use"]["input"]["required"] = json!(["query"]);
        let found = travels(&raw, picked(), Some(r#"{"query":{}}"#)).await;
        assert_eq!(found.unwrap().unwrap(), r#"{"query":{}}"#);
    }
}

#[tokio::test]
async fn the_whole_input_as_the_body_goes_beside_declared_parameters() {
    for edition in EDITIONS {
        for expression in [r#"{"body": $}"#, "{ 'body':\n$ }"] {
            let target = json!({
                "parameters":[parameter("dry", "query", json!({"type":"boolean"}))],
                "requestBody":{"content":{"application/json":{}}},
                "responses":done()
            });
            let raw = bound(edition, "post", "/jobs", target, expression.into());
            assert!(refused(&raw, picked()).contains("dry in the query"));
            let how = || picked().accept(Loss::Parameters);
            for given in [Some("[1]"), Some("{}"), Some("null"), None] {
                let got = travels(&raw, how(), given).await.unwrap();
                assert_eq!(got.as_deref(), given);
            }
            let ask = Request::post("/shop/jobs?dry=true");
            bad(by_hand(&mount(&raw, how()), ask, b""), At::Query, "dry");
        }
        for expression in [
            r#"{"body": $.a}"#,
            r#"{"bo dy": $}"#,
            r#"{"body": $, "query": {}}"#,
        ] {
            let target =
                json!({"requestBody":{"content":{"application/json":{}}},"responses":done()});
            let raw = bound(edition, "post", "/jobs", target, expression.into());
            let why = refused(&raw, picked());
            assert!(why.contains("input is an expression"), "{why}");
        }
    }
}

/// OA31-098: the login that the caller elects supplies such a parameter. No input can, so
/// what arrives is the key. Where the binding maps it, the two look alike.
#[tokio::test]
async fn a_key_that_the_source_also_declares_as_a_parameter() {
    let context = json!({"credentials":{"https://shop.example":{"login":"K"}}});
    let context = JsonValue::parse(context.to_string()).unwrap();
    let context = Context::new(context.try_into().unwrap()).unwrap();
    for edition in EDITIONS {
        for needed in [false, true] {
            // A header name has no case, and a query name does.
            for (at, name, scheme) in [
                ("query", "api_key", "api_key"),
                ("header", "X-Key", "x-kEY"),
                ("cookie", "sid", "sid"),
            ] {
                let mut key = parameter(name, at, text());
                key["required"] = needed.into();
                let target = plain(json!([key, required(parameter("tag", "query", text()))]));
                let map = json!({"query":{"tag":"tag"}});
                let mut raw = bound(edition, "get", "/orders", target, map);
                raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
                api(&mut raw)["components"]["securitySchemes"]["login"] =
                    json!({"type":"apiKey","in":at,"name":scheme});
                api(&mut raw)["security"] = json!([{"login":[]}]);

                let document = conformant(&raw);
                let host = Host::mounted(mount(&raw, picked()), Gives::One(None));
                let given = r#"{"tag":"a"}"#;
                let login = Some(context.clone());
                let seen = call_with(&host, &document, "picked", Some(given), login).await;
                assert_eq!(seen.error, None);
                let (_, input) = host.reached.lock().unwrap().pop().unwrap();
                assert_eq!(input.unwrap().text(), given);
                let sent = host.sent.lock().unwrap().pop().unwrap();
                let mounts = mount(&raw, picked());
                assert!(!noted(&mounts, &["accepted"]), "{:?}", mounts.notes());
                let one = mounts.find(&Method::GET, "/orders").one().unwrap();
                let keys = one
                    .query_keys(&get(Method::GET, &sent))
                    .into_iter()
                    .map(|(scheme, text)| (scheme.to_owned(), text))
                    .collect::<Vec<_>>();
                match at {
                    "query" => assert_eq!(keys, [("login".to_owned(), "K".to_owned())]),
                    _ => assert!(keys.is_empty() && !sent.contains('K'), "{sent}"),
                }

                // Mapped, it could be either, whatever the binding puts there.
                for slot in [json!("tag"), json!({"const":"K"})] {
                    let mut both = raw.clone();
                    both["bindings"]["picked"]["data"]["input"][at][name] = slot;
                    let why = refused(&both, picked());
                    let place = format!("in the {at} is mapped");
                    for part in [&*place, "security scheme login", "as its login"] {
                        assert!(why.contains(part), "{why}");
                    }
                }
            }
        }
    }
}

#[test]
fn the_security_of_the_operation_is_the_one_that_applies() {
    for edition in EDITIONS {
        for (own, effective) in [
            (None, json!([{"a":["read"]}])),
            (Some(json!([])), json!([])),
            (Some(json!([{},{"a":[]}])), json!([{},{"a":[]}])),
        ] {
            let mut target = plain(json!([]));
            if let Some(own) = own {
                target["security"] = own;
            }
            let mut raw = bound(edition, "get", "/a", target, json!({}));
            raw["operations"]["use"]["input"] = false.into();
            api(&mut raw)["security"] = json!([{"a":["read"]}]);
            api(&mut raw)["components"]["securitySchemes"]["a"] =
                json!({"type":"http","scheme":"bearer"});
            let mounts = mount(&raw, picked());
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            assert_eq!(*one.security(), effective);
        }
    }
}

#[test]
fn a_difference_between_the_source_and_the_operation_is_named() {
    for edition in EDITIONS {
        let note = |source: Value, own: Value| {
            let target = plain(json!([required(parameter("kind", "query", source))]));
            let map = json!({"query":{"kind":"kind"}});
            let mut raw = bound(edition, "get", "/orders", target, map);
            raw["operations"]["use"]["input"] = object(json!({"kind":own}), &["kind"]);
            Mounts::new(&conformant(&raw), ["picked"]).map(|it| it.notes().to_vec())
        };
        let about = |notes: Vec<String>, what: &str| {
            let found: Vec<_> = notes
                .iter()
                .filter(|it| it.starts_with("use: kind in the query: "))
                .collect();
            assert_eq!(found.len(), 1, "{notes:?}");
            assert!(found[0].contains(what), "{notes:?}");
        };
        let listed = json!({"type":"string","enum":["a","b"]});
        about(
            note(listed.clone(), text()).unwrap(),
            "the operation's schema allows values that the source does not describe",
        );
        about(
            note(text(), listed.clone()).unwrap(),
            "the source allows values that the operation's schema refuses",
        );
        let same = note(listed.clone(), listed).unwrap();
        assert!(
            !same.iter().any(|it| it.contains("kind in the query: ")),
            "{same:?}"
        );
        // No value has both types, so no request could be right.
        let why = reasons(note(json!({"type":"integer"}), text()));
        assert!(
            why.contains("integer in the source and string in the operation"),
            "{why}"
        );
        let list = |ty: &str| json!({"type":"array","minItems":1,"items":{"type":ty}});
        let why = reasons(note(list("boolean"), list("string")));
        assert!(why.contains("a list of boolean"), "{why}");
        assert!(note(json!({"type":"number"}), json!({"type":"integer"})).is_ok());
    }
}

#[test]
fn an_unclear_comparison_is_said_as_such() {
    for edition in EDITIONS {
        let outside = json!({"$ref":"https://elsewhere.example/kinds.json"});
        let body = json!({"content":{"application/json":{"schema":outside}}});
        let target = json!({"requestBody":body,"responses":done()});
        let map = json!({"body":"kind"});
        let mut raw = bound(edition, "post", "/kinds", target, map);
        raw["operations"]["use"]["input"] = object(json!({"kind":text()}), &["kind"]);
        let mounts = mount(&raw, picked());
        assert!(
            noted(&mounts, &["use: the body: ", "cannot be told"]),
            "{:?}",
            mounts.notes()
        );
    }
}

#[test]
fn both_sides_say_whether_a_value_has_to_be_there() {
    for edition in EDITIONS {
        for source in [false, true] {
            for own in [false, true] {
                let mut one = parameter("kind", "query", text());
                one["required"] = source.into();
                let map = json!({"query":{"kind":"kind"}});
                let mut raw = bound(edition, "get", "/orders", plain(json!([one])), map);
                let needs: &[&str] = if own { &["kind"] } else { &[] };
                raw["operations"]["use"]["input"] = object(json!({"kind":text()}), needs);
                let how = match source || own {
                    true => picked(),
                    false => picked().accept(Loss::NoInput),
                };
                let mounts = mount(&raw, how);
                let said = |part: &str| noted(&mounts, &[part]);
                assert_eq!(said("requires kind in the query"), source && !own);
                assert_eq!(said("leave out kind in the query"), own && !source);
                let answer = by_hand(&mounts, Request::get("/shop/orders"), b"");
                match source || own {
                    true => bad(answer, At::Query, "kind"),
                    false => assert_eq!(answer.unwrap().unwrap(), "{}"),
                }
            }
        }
    }
}

#[tokio::test]
async fn a_source_document_can_be_json_or_yaml_text() {
    for edition in EDITIONS {
        let yaml = format!(
            "openapi: {}
info: {{title: Shop, version: '1'}}
servers:
  - url: https://shop.example/shop
paths:
  /orders/{{id}}:
    get:
      parameters:
        - {{name: id, in: path, required: true, schema: {{type: string}}}}
      responses:
        '204': {{description: Done}}
",
            edition.0
        );
        let target = plain(json!([required(parameter("id", "path", text()))]));
        let map = json!({"path":{"id":"id"}});
        let mut raw = bound(edition, "get", "/orders/{id}", target, map);
        raw["operations"]["use"]["input"] = object(json!({"id":text()}), &["id"]);
        let written = api(&mut raw).to_string();
        for document in [written, yaml] {
            *api(&mut raw) = document.into();
            let given = r#"{"id":"7"}"#;
            let got = travels(&raw, picked(), Some(given)).await;
            assert_eq!(got.unwrap().unwrap(), given);
        }
        *api(&mut raw) = "openapi: [".into();
        let why = refused(&raw, picked());
        assert!(why.contains("the source cannot be read"), "{why}");
    }
}

#[test]
fn a_target_that_is_not_there_is_named_as_such() {
    for edition in EDITIONS {
        let mut raw = bound(edition, "get", "/a", plain(json!([])), json!({}));
        raw["bindings"]["picked"]["data"]["method"] = "put".into();
        let why = refused(&raw, picked());
        assert!(why.contains("the binding's target cannot be read"), "{why}");
    }
}

#[test]
fn members_that_mean_nothing_are_ignored_and_others_are_named() {
    for edition in EDITIONS {
        let mut raw = bound(edition, "get", "/a", plain(json!([])), json!({}));
        raw["operations"]["use"]["input"] = false.into();
        raw["bindings"]["picked"]["data"]["x-note"] = json!({"any":1});
        mount(&raw, picked());
        for (name, value) in [
            ("output", json!("$.a")),
            ("responseRecords", json!(true)),
            ("partMedia", json!({"a":"text/plain"})),
        ] {
            let mut other = raw.clone();
            other["bindings"]["picked"]["data"][name] = value;
            let why = refused(&other, picked());
            // The 3.2 kind has no such member, and the adapter says so itself.
            let said = match (name, edition.1) {
                ("responseRecords", KIND_32) => format!("{name} is not available"),
                ("output", _) => "output is an expression".to_owned(),
                _ => format!("states {name}"),
            };
            assert!(why.contains(&said), "{why}");
        }
        raw["bindings"]["picked"]["data"]["failure"] = "$.a".into();
        let why = refused(&raw, picked());
        assert!(why.contains("failure is an expression"), "{why}");
    }
}

fn varied(edition: (&str, &str)) -> Value {
    let target = plain(json!([required(parameter("id", "path", text()))]));
    let map = json!({"path":{"id":"id"}});
    let mut raw = bound(edition, "get", "/orders/{id}", target, map);
    raw["operations"]["use"]["input"] = object(json!({"id":text()}), &["id"]);
    let api = api(&mut raw);
    api["servers"] = json!([{"url":"https://{region}.shop.example/{base}",
        "variables":{"region":{"default":"eu"},
            "base":{"default":"shop","enum":["shop","store"]}}}]);
    api["paths"]["/recent"] = json!({"servers":[{"url":"https://eu.shop.example/shop/orders"}],
        "get":{"responses":done()}});
    raw
}

/// `/shop/orders/recent` is also `/recent` under its own server. Under `/store` the two have
/// no address in common.
#[test]
fn a_server_variable_has_the_authors_value_or_its_default() {
    for edition in EDITIONS {
        let raw = varied(edition);
        assert!(refused(&raw, picked()).contains("server paths"));
        let apart = mount(&raw, picked().server_variable("base", "store"));
        assert!(apart.find(&Method::GET, "/orders/recent").one().is_some());
        assert!(!noted(&apart, &["its default"]));

        let mut usual = raw.clone();
        let paths = &mut api(&mut usual)["paths"];
        paths.as_object_mut().unwrap().remove("/recent");
        let mounts = mount(&usual, picked());
        assert!(noted(&mounts, &["server variable base", "default shop"]));
        // It is in the host's name only, which no route here depends on.
        assert!(!noted(&mounts, &["server variable region"]));

        for (name, value, part) in [
            ("base", "elsewhere", "none of them"),
            ("bass", "shop", "no server of the source has it"),
        ] {
            let why = refused(&usual, picked().server_variable(name, value));
            assert!(why.contains(name) && why.contains(part), "{why}");
        }
        let two = ["shop", "store"].map(|value| picked().server_variable("base", value));
        let why = reasons(Mounts::new(&conformant(&usual), two));
        assert!(why.contains("two values"), "{why}");
    }
}

#[test]
fn a_path_item_that_is_not_read_keeps_only_its_own_addresses() {
    for edition in EDITIONS {
        for (path, taken) in [("/customers/recent", false), ("/orders/recent", true)] {
            let mut raw = varied(edition);
            api(&mut raw)["servers"] = json!([{"url":"https://shop.example/shop"}]);
            let paths = &mut api(&mut raw)["paths"];
            paths.as_object_mut().unwrap().remove("/recent");
            paths[path] = json!({"$ref":"https://elsewhere.example/a.json#/x"});
            let mounts = mount(&raw, picked());
            let find = |path: &str| mounts.find(&Method::GET, path).one().is_some();
            assert!(find("/orders/7"));
            assert_eq!(find("/orders/recent"), !taken);
            assert_eq!(noted(&mounts, &[path, "cannot be read"]), taken);
        }
    }
}

fn answering(edition: (&str, &str), responses: Value) -> Value {
    let target = json!({"responses":responses});
    let mut raw = bound(edition, "get", "/a", target, json!({}));
    raw["operations"]["use"] = json!({"input":false,"output":{"type":"object"}});
    raw
}
fn content(schema: Value) -> Value {
    json!({"description":"-","content":{"application/json":{"schema":schema}}})
}

#[tokio::test]
async fn the_author_chooses_the_status_that_the_source_leaves_open() {
    let one = || content(json!({"type":"object"}));
    for edition in EDITIONS {
        for (responses, choice, part) in [
            (json!({"2XX":one()}), 203, "declared as 2XX"),
            (json!({"200":one(),"201":one()}), 201, "several successes"),
            (json!({"default":one()}), 200, "`default`"),
        ] {
            let raw = answering(edition, responses);
            let why = refused(&raw, picked());
            assert!(
                why.contains(part) && why.contains("Mount::success"),
                "{why}"
            );
            let mounts = mount(&raw, picked().success(choice));
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let value = JsonValue::parse(r#"{"a":1}"#).unwrap();
            assert_eq!(one.answer(Some(&value)).unwrap().status(), choice);
            assert!(one.answer(None).is_err());
            let host = Host::mounted(mounts, Gives::One(Some(json!({"a":1}))));
            let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
            assert_eq!(seen.error, None);
            assert_eq!(seen.values, [r#"{"a":1}"#]);
        }
        let raw = answering(edition, json!({"200":one()}));
        for (status, part) in [(201, "declares no 201"), (404, "no success status")] {
            assert!(refused(&raw, picked().success(status)).contains(part));
        }
        let both = picked().success(200).success(200);
        assert!(refused(&raw, both).contains("two statuses"));
    }
}

#[tokio::test]
async fn a_failure_that_callers_read_as_a_value_is_answered_as_one() {
    for edition in EDITIONS {
        let one = || content(json!({"type":"object"}));
        let mut raw = answering(
            edition,
            json!({"200":one(),"404":one(),"409":one(),"5XX":one(),
                "422":{"description":"-"}}),
        );
        raw["bindings"]["picked"]["data"]["failure"] = json!(["404", "422"]);
        let gone = Gives::Outcome(404, json!({"gone":true}));
        let host = Host::mounted(mount(&raw, picked()), gone);
        let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
        assert_eq!(seen.error, None);
        assert_eq!(seen.values, [r#"{"gone":true}"#]);
        let host = Host::mounted(mount(&raw, picked()), Gives::Fails(503));
        let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
        assert!(seen.values.is_empty() && seen.error.is_some());

        let mounts = mount(&raw, picked());
        let one = mounts.find(&Method::GET, "/a").one().unwrap();
        let status = |status: u16| StatusCode::from_u16(status).unwrap();
        let value = JsonValue::parse("{}").unwrap();
        let empty = one.outcome(status(422), None).unwrap();
        assert!(empty.status() == 422 && empty.body().is_empty());
        // Callers read none of these as a value, or the source does not declare it so.
        for (code, value) in [
            (409, Some(&value)),
            (200, Some(&value)),
            (404, None),
            (422, Some(&value)),
            (410, Some(&value)),
        ] {
            assert!(one.outcome(status(code), value).is_err(), "{code}");
        }
        let fail = |code: u16, media: &str| one.failure(failing(code, media, b"{}"));
        for code in [409, 502] {
            assert_eq!(fail(code, "application/json").unwrap().status(), code);
        }
        for (code, media) in [
            (404, "application/json"),
            (418, "application/json"),
            (409, "text/plain"),
            (200, "application/json"),
        ] {
            assert!(fail(code, media).is_err(), "{code} {media}");
        }
    }
}

/// The kind never reads the operation's schema. This package does, so that no member that
/// callers may give is lost without a word.
#[test]
fn a_member_map_needs_an_operation_that_states_its_input() {
    for edition in EDITIONS {
        let target = json!({"requestBody":{"content":{"application/json":{"schema":{}}}},
            "responses":done()});
        let mut raw = bound(edition, "post", "/a", target, json!({"body":"note"}));
        let why = refused(&raw, picked());
        assert!(why.contains("the operation states no input"), "{why}");
        raw["operations"]["use"]["input"] = object(json!({"note":{}}), &["note"]);
        mount(&raw, picked());
    }
}

/// The host's limits are on the body as it was sent, for an existing binding too. As a native
/// request the input has a member for the body, and an operation's own member can hold it.
#[test]
fn a_body_at_a_limit_is_read_as_a_member_of_the_input() {
    for edition in EDITIONS {
        let note = |name: &str| object(json!({(name):{}}), &[name]);
        for (map, input) in [
            (json!({"body":"note"}), note("note")),
            (Value::Null, note("body")),
            (json!("{\"body\": $}"), json!({})),
        ] {
            let target = json!({"requestBody":{"content":{"application/json":{"schema":{}}}},
                "responses":done()});
            let mut raw = bound(edition, "post", "/a", target, map);
            raw["operations"]["use"]["input"] = input;
            let mounts = mount(&raw, picked());
            let one = mounts.find(&Method::POST, "/a").one().unwrap();
            let read = |body: &str, limits| {
                let request = Request::post("/shop/a");
                let request = request.header(header::CONTENT_TYPE, "application/json");
                let (parts, ()) = request.body(()).unwrap().into_parts();
                let read = one.decode(&parts, "/a", body.as_bytes(), limits);
                read.map(|it| it.is_some())
                    .map_err(|why| (why.status, why.at))
            };
            let refused = Err((StatusCode::BAD_REQUEST, At::Body));
            for depth in [1, 3, JsonLimits::default().max_depth, 20_000] {
                let mut limits = JsonLimits::default();
                limits.max_depth = depth;
                let nested = |levels: usize| "[".repeat(levels) + &"]".repeat(levels);
                assert_eq!(read(&nested(depth), limits), Ok(true), "{depth}");
                assert_eq!(read(&nested(depth + 1), limits), refused, "{depth}");
            }
            let mut limits = JsonLimits::default();
            limits.max_bytes = 7;
            assert_eq!(read("[1,2,3]", limits), Ok(true));
            assert_eq!(read("[1,2,34]", limits), refused);
        }
    }
}

fn ok(response: Result<http::Response<Vec<u8>>, impl std::fmt::Debug>) -> bool {
    response.is_ok()
}
/// An operation whose answers with 401 are listed in `failure`, under this security.
fn guarded(
    edition: (&str, &str),
    (method, path): (&str, &str),
    listed: &str,
    security: &Value,
) -> Value {
    let one = || content(json!({"type":"object"}));
    let target = json!({"responses":{"200":one(),"401":one()}});
    let mut raw = bound(edition, method, path, target, json!({}));
    raw["operations"]["use"] = json!({"input":false,"output":{"type":"object"}});
    raw["bindings"]["picked"]["data"]["failure"] = json!([listed]);
    api(&mut raw)["security"] = security.clone();
    api(&mut raw)["components"]["securitySchemes"] = json!({
        "login":{"type":"http","scheme":"bearer"},
        "digest":{"type":"http","scheme":"digest"},
        "wire":{"type":"mutualTLS"},
        "old":{"type":"http","scheme":"bearer","deprecated":true},
        "key":{"type":"apiKey","in":"query","name":"k"},
        "away":{"$ref":"https://elsewhere.example/a.json#/x"}});
    raw
}

/// OA31-124, which the adapter holds with its test
/// `a_first_request_401_asks_for_the_destinations_credentials_again`: a login from the context
/// that the host rejects is asked for again. Only a caller that can have sent its request
/// twice, with a method that is not safe, reads the content as a value.
#[tokio::test]
async fn a_listed_401_asks_for_a_login_also_where_one_was_rejected() {
    for edition in EDITIONS {
        for security in [json!([{"login":[]}]), json!([{}, {"login":[]}])] {
            for (method, resends, listed) in [
                ("get", false, "401"),
                ("get", true, "4XX"),
                ("post", false, "4XX"),
                ("post", true, "401"),
            ] {
                let raw = guarded(edition, (method, "/a"), listed, &security);
                let doc = conformant(&raw);
                let mounts = mount(&raw, picked());
                let parts = ["a 401 as a request to sign in", "content as a value"];
                assert!(noted(&mounts, &parts), "{:?}", mounts.notes());
                let mut host = Host::mounted(mounts, Gives::Fails(401));
                host.resends = resends;
                let value = method == "post" && resends;
                let expected = |value: bool| match value {
                    true => (vec![r#"{"error":"down"}"#.to_owned()], None),
                    false => (vec![], Some("CONTEXT_REQUIRED".to_owned())),
                };

                // Without a login the caller is asked before it sends, or sends and is asked.
                let open = security[0] == json!({});
                let seen = call_with(&host, &doc, "picked", None, None).await;
                assert_eq!((seen.values, seen.error), expected(open && value));
                assert_eq!(host.reached.lock().unwrap().len(), usize::from(open));

                let rejected = login("REJECTED");
                let seen = call_with(&host, &doc, "picked", None, rejected).await;
                assert_eq!((seen.values, seen.error), expected(value), "{method}");
                assert_eq!(host.reached.lock().unwrap().len(), 1 + usize::from(open));
            }
        }
    }
}

#[tokio::test]
async fn a_listed_401_is_a_value_where_nobody_can_sign_in() {
    for edition in EDITIONS {
        for listed in ["401", "4XX"] {
            let raw = guarded(edition, ("get", "/a"), listed, &json!([]));
            let gives = Gives::Outcome(401, json!({"login":false}));
            let host = Host::mounted(mount(&raw, picked()), gives);
            let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
            assert_eq!(seen.error, None);
            assert_eq!(seen.values, [r#"{"login":false}"#]);
        }
    }
}

#[test]
fn the_security_says_what_a_listed_401_is() {
    const VALUE: (bool, bool) = (true, false);
    const LOGIN: (bool, bool) = (false, true);
    const EITHER: (bool, bool) = (false, false);
    let mut wrong = vec![];
    for (at, edition) in EDITIONS.into_iter().enumerate() {
        for (security, path, expected) in [
            (json!([]), "/a", [VALUE; 2]),
            (json!([{}]), "/a", [VALUE; 2]),
            (json!([{"login":[]}]), "/a", [LOGIN; 2]),
            (json!([{}, {"login":[]}]), "/a", [LOGIN; 2]),
            (json!([{"key":[]}]), "/a", [LOGIN; 2]),
            // No answer to a 401: a client certificate, and what nobody can use.
            (json!([{"login":[],"wire":[]}]), "/a", [VALUE; 2]),
            (json!([{}, {"digest":[]}]), "/a", [VALUE; 2]),
            // OpenAPI 3.2 asks only the caller that chose a deprecated scheme.
            (json!([{"old":[]}]), "/a", [LOGIN, EITHER]),
            (json!([{"old":[]}, {"login":[]}]), "/a", [LOGIN; 2]),
            // Nothing is fetched here. In 3.2 every caller then chooses its login.
            (json!([{"away":[]}]), "/a", [EITHER; 2]),
            (json!([{"away":[]}, {"login":[]}]), "/a", [LOGIN, EITHER]),
            // The path has a pair of the key's name. In the second it is a parameter's, and so
            // supplies the key.
            (json!([{}, {"key":[]}]), "/a?k=1", [VALUE; 2]),
            (json!([{"key":[]}]), "/a?k=2", [VALUE; 2]),
            (json!([{"key":[],"login":[]}]), "/a?k=2", [LOGIN; 2]),
        ] {
            let mut raw = guarded(edition, ("get", path), "401", &security);
            if path.ends_with("k=2") {
                let k = json!([required(parameter("k", "query", text()))]);
                api(&mut raw)["paths"][path]["get"]["parameters"] = k;
            }
            let mounts = mount(&raw, picked());
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let value = JsonValue::parse("{}").unwrap();
            let found = (
                ok(one.outcome(StatusCode::UNAUTHORIZED, Some(&value))),
                ok(one.failure(failing(401, "application/json", b"{}"))),
            );
            let said = (
                noted(&mounts, &["read a 401 as a value and others as"]),
                noted(&mounts, &["read a 401 as a request to sign in"]),
            );
            let expected = expected[at];
            if found != expected || said != (expected == EITHER, expected == LOGIN) {
                wrong.push(format!(
                    "{} {security} {path}: {found:?} {:?}",
                    edition.0,
                    mounts.notes()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// OA31-046 and OA31-117 speak of every final answer other than a 2xx. A 3xx without a
/// `Location` is final (OA31-113), and a 407 is a proxy's.
#[tokio::test]
async fn a_final_redirection_is_a_failure_or_a_listed_value_and_a_407_is_no_value() {
    let status = |status: u16| StatusCode::from_u16(status).unwrap();
    let value = JsonValue::parse("{}").unwrap();
    for edition in EDITIONS {
        let one = || content(json!({"type":"object"}));
        let mut raw = answering(
            edition,
            json!({"200":one(),"302":one(),"304":{"description":"-"},"default":one()}),
        );
        let gone = json!({"gone":true});
        for listed in [false, true] {
            if listed {
                raw["bindings"]["picked"]["data"]["failure"] = json!(["302", "304", "407"]);
            }
            let mounts = mount(&raw, picked());
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let fail =
                |code: u16, body: &[u8]| ok(one.failure(failing(code, "application/json", body)));
            assert_eq!(fail(302, b"{}"), !listed);
            assert_eq!(fail(304, b""), !listed);
            assert_eq!(fail(407, b"{}"), !listed);
            assert_eq!(ok(one.outcome(status(302), Some(&value))), listed);
            assert_eq!(ok(one.outcome(status(304), None)), listed);
            assert!(!ok(one.outcome(status(407), Some(&value))));
            assert!(!fail(304, b"{}") && !ok(one.outcome(status(304), Some(&value))));
            // `default` is there for them, and they are no failures.
            assert!([100, 199, 201, 299, 600].iter().all(|it| !fail(*it, b"{}")));

            let gives = match listed {
                true => Gives::Outcome(302, gone.clone()),
                false => Gives::Fails(302),
            };
            let host = Host::mounted(mount(&raw, picked()), gives);
            let seen = call_with(&host, &conformant(&raw), "picked", None, None).await;
            let expected = match listed {
                true => (vec![gone.to_string()], None),
                false => (vec![], Some("openbindings.openapi.status".to_owned())),
            };
            assert_eq!((seen.values, seen.error), expected);
        }
    }
}

/// OA31-092, with the callers' own adapter.
#[tokio::test]
async fn a_fixed_path_takes_a_value_from_a_template_only_with_the_same_method() {
    for edition in EDITIONS {
        for (method, arrives) in [("post", true), ("get", false)] {
            let target = plain(json!([required(parameter("id", "path", text()))]));
            let map = json!({"path":{"id":"id"}});
            let mut raw = bound(edition, "get", "/orders/{id}", target, map);
            raw["operations"]["use"]["input"] = object(json!({"id":text()}), &["id"]);
            api(&mut raw)["paths"]["/orders/recent"] = json!({(method):{"responses":done()}});
            let given = r#"{"id":"recent"}"#;
            let got = travels(&raw, picked(), Some(given)).await;
            assert_eq!(got.is_ok(), arrives, "{got:?}");
            if arrives {
                assert_eq!(got.unwrap().unwrap(), given);
            }
            let mounts = mount(&raw, picked());
            let found = mounts.find(&Method::GET, "/orders/recent").one();
            assert_eq!(found.is_some(), arrives);
        }
    }
}

#[test]
fn a_refusal_that_the_source_does_not_describe_is_named() {
    for edition in EDITIONS {
        for (key, response, part) in [
            (None, Value::Null, Some("does not declare")),
            (Some("400"), content(json!({})), Some("Mounted::failure")),
            (
                Some("4XX"),
                json!({"description":"-"}),
                Some("declares no content"),
            ),
            (
                Some("400"),
                json!({"description":"-","content":{"text/*":{}}}),
                None,
            ),
        ] {
            let mut responses = json!({"200":content(json!({"type":"object"}))});
            if let Some(key) = key {
                responses[key] = response;
            }
            let mut raw = answering(edition, responses);
            let mounts = mount(&raw, picked());
            assert_eq!(noted(&mounts, &["answered with 400"]), part.is_some());
            if let Some(part) = part {
                assert!(noted(&mounts, &["answered with 400", part]), "{part}");
            }
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let parts = get(Method::GET, "/a?b=SECRET");
            let read = one.decode(&parts, "/a", b"", JsonLimits::default());
            let why = read.unwrap_err();
            // The reason comes only in a form that the source declares, or where it says nothing.
            match (part, one.refuse(&why)) {
                (Some("Mounted::failure"), Err(_)) => {}
                (_, Ok(answer)) => {
                    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
                    let reason = match part {
                        Some("declares no content") => "",
                        _ => &why.message,
                    };
                    assert_eq!(answer.body().as_slice(), reason.as_bytes());
                }
                (_, answer) => panic!("{part:?}: {answer:?}"),
            }
            if key == Some("400") {
                raw["bindings"]["picked"]["data"]["failure"] = json!(["400"]);
                let mounts = mount(&raw, picked());
                assert!(noted(&mounts, &["answered with 400", "read as a value"]));
                let one = mounts.find(&Method::GET, "/a").one().unwrap();
                let why = one.refuse(&why).unwrap_err().to_string();
                assert!(why.contains("Mounted::failure") && why.contains("Mounted::outcome"));
                assert!(!why.contains("SECRET"));
            }
        }
    }
}

/// The two ways on that `Mounted::refuse` names where callers read its status as a value.
#[test]
fn a_refusal_that_would_be_a_value_has_two_other_answers() {
    for edition in EDITIONS {
        let one = || content(json!({"type":"object"}));
        let responses = json!({"200":one(),"400":one(),"409":one()});
        let mut raw = answering(edition, responses);
        raw["bindings"]["picked"]["data"]["failure"] = json!(["400"]);
        let mounts = mount(&raw, picked());
        let one = mounts.find(&Method::GET, "/a").one().unwrap();
        let parts = get(Method::GET, "/a?b=1");
        let why = one.decode(&parts, "/a", b"", JsonLimits::default());
        assert!(one.refuse(&why.unwrap_err()).is_err());
        let json = "application/json";
        assert!(ok(one.failure(failing(409, json, b"{}"))));
        assert!(!ok(one.failure(failing(400, json, b"{}"))));
        let value = JsonValue::parse("{}").unwrap();
        assert!(ok(one.outcome(StatusCode::BAD_REQUEST, Some(&value))));
    }
}

/// GET and PUT at one path are mounted. Its DELETE is not, and neither is a fixed path for GET.
fn orders(edition: (&str, &str)) -> Value {
    let id = || plain(json!([required(parameter("id", "path", text()))]));
    let map = json!({"path":{"id":"id"}});
    let mut raw = bound(edition, "get", "/orders/{id}", id(), map);
    raw["operations"]["use"]["input"] = object(json!({"id":text()}), &["id"]);
    raw["bindings"]["put"] = raw["bindings"]["picked"].clone();
    raw["bindings"]["put"]["data"]["method"] = json!("put");
    let paths = &mut api(&mut raw)["paths"];
    paths["/orders/{id}"]["put"] = id();
    paths["/orders/{id}"]["delete"] = id();
    paths["/orders/recent"] = json!({"get":{"responses":done()}});
    raw
}

/// What a 405 says in `Allow` is true of this host, whatever the source has besides.
#[test]
fn another_method_is_answered_with_the_mounted_ones() {
    for edition in EDITIONS {
        let document = conformant(&orders(edition));
        let both = Mounts::new(&document, ["picked", "put"]).unwrap();
        let first = Mounts::new(&document, ["picked"]).unwrap();
        let (get, put) = (Method::GET, Method::PUT);
        for (mounts, method, path, allow) in [
            (&both, Method::DELETE, "/orders/7", vec![&get, &put]),
            (&both, Method::HEAD, "/orders/7", vec![&get, &put]),
            (&both, Method::GET, "/orders/recent", vec![&put]),
            (&both, Method::GET, "/orders/%72ecent", vec![&put]),
            (&both, Method::DELETE, "/orders/recent", vec![&put]),
            (&first, Method::PUT, "/orders/7", vec![&get]),
            (&first, Method::PUT, "/orders/recent", vec![]),
            (&first, Method::GET, "/orders/recent", vec![]),
            (&both, Method::GET, "/orders", vec![]),
        ] {
            let found = match mounts.find(&method, path) {
                Found::One(_) => panic!("{method} {path} is mounted"),
                Found::Method(methods) => methods,
                Found::Nothing => vec![],
            };
            assert_eq!(found.iter().collect::<Vec<_>>(), allow, "{method} {path}");
        }
        for method in [get, put] {
            let one = both.find(&method, "/orders/7").one().unwrap();
            assert_eq!(one.operation(), "use");
        }
    }
}

/// What RFC 3986 says of each character in a path. The three sets are written out, so that
/// nothing under test decides what is right. These say the same with and without a percent sign
/// (section 6.2.2.2).
const UNRESERVED: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
/// These say something else in a triple (sections 2.2 and 3.3).
const DELIMITERS: &str = "!$&'()*+,;=:@";
/// These stand in a triple only. A key of a source can still have them as themselves.
const ENCODED: &str = " \"#%/<>?[\\]^`{|}üé日😀";
/// These cannot, since they divide a key.
const DIVIDE: &str = "/?#{}";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Spelling {
    Raw,
    Upper,
    Lower,
}
use Spelling::*;
const SPELLINGS: [Spelling; 3] = [Raw, Upper, Lower];

/// This character within a path below `/orders/`.
fn spelled(one: char, how: Spelling) -> String {
    let text = one.to_string();
    let octets = text.bytes();
    let inner: String = match how {
        Raw => text,
        Upper => octets.map(|it| format!("%{it:02X}")).collect(),
        Lower => octets.map(|it| format!("%{it:02x}")).collect(),
    };
    format!("/orders/x{inner}y")
}
/// Whether two spellings of a character are two addresses.
fn apart(one: char, a: Spelling, b: Spelling) -> bool {
    DELIMITERS.contains(one) && (a == Raw) != (b == Raw)
}
fn characters() -> Vec<char> {
    let all = [UNRESERVED, DELIMITERS, ENCODED].concat();
    let mut visible: Vec<_> = all.chars().filter(char::is_ascii).collect();
    visible.sort_unstable();
    assert_eq!(visible, (' '..='~').collect::<Vec<_>>(), "each once");
    all.chars().collect()
}

/// A key of the source keeps exactly the requests that mean it from the template beside it.
#[test]
fn a_key_of_the_source_is_reserved_in_each_spelling_that_means_it() {
    for edition in EDITIONS {
        for key in SPELLINGS {
            let mut all = characters();
            all.retain(|one| key != Raw || !DIVIDE.contains(*one));
            let mut raw = orders(edition);
            for one in &all {
                api(&mut raw)["paths"][spelled(*one, key)] = json!({"get":{"responses":done()}});
            }
            let mounts = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
            let now = mounts.targets("/shop", "shop");
            for one in all {
                for sent in SPELLINGS {
                    if sent == Raw && ENCODED.contains(one) {
                        continue; // No request holds it so.
                    }
                    let path = spelled(one, sent);
                    let reaches = apart(one, key, sent);
                    let found = mounts.find(&Method::GET, &path).one();
                    assert_eq!(found.is_some(), reaches, "{key:?} {path}");
                    let was = Target {
                        method: "GET".into(),
                        path: format!("/shop{path}"),
                        owner: "shop".into(),
                        operation: "earlier".into(),
                        except: vec![],
                        reserved: vec![],
                    };
                    let named = reassigned(&[was], &now, |_, _| false);
                    assert_eq!(named.len(), usize::from(reaches), "{key:?} {path}");
                }
            }
        }
    }
}

/// New addresses: two of them are one where their spellings mean the same, and the note stands
/// exactly where a caller writes the fixed path for a text.
#[test]
fn new_addresses_are_told_apart_by_what_each_spelling_means() {
    let with = json!({"input": object(json!({"id": text()}), &["id"])});
    let none = json!({"input": false});
    let document = document(json!({"any": with, "one": none, "two": none}));
    let at = |path: &str| Place::at("GET", path);
    for one in characters() {
        for a in SPELLINGS {
            let fixed = spelled(one, a);
            let made = set(
                &document,
                vec![("any", at("/orders/{id}")), ("one", at(&fixed))],
            );
            if a == Raw && ENCODED.contains(one) {
                // Some of these divide the path, and then it is another one.
                assert!(made.is_err() || DIVIDE.contains(one), "{fixed}");
                continue;
            }
            let made = made.unwrap();
            let noted = made.notes().iter().any(|it| it.contains("cannot ask for"));
            // Callers percent-encode a delimiter in a text.
            let written = !(a == Raw && DELIMITERS.contains(one));
            assert_eq!(noted, written, "{fixed}");
            for b in SPELLINGS {
                if b == Raw && ENCODED.contains(one) {
                    continue;
                }
                let other = spelled(one, b);
                let both = set(&document, vec![("one", at(&fixed)), ("two", at(&other))]);
                assert_eq!(both.is_ok(), apart(one, a, b), "{fixed} and {other}");
            }
        }
    }
}

/// Octets that are no text are no value of a field, and the key keeps them all the same.
#[test]
fn a_key_with_octets_that_are_no_text_is_reserved() {
    for edition in EDITIONS {
        let mut raw = orders(edition);
        api(&mut raw)["paths"]["/orders/%ff"] = json!({"get":{"responses":done()}});
        let mounts = Mounts::new(&conformant(&raw), ["picked"]).unwrap();
        assert!(mounts.find(&Method::GET, "/orders/%FF").one().is_none());
        assert!(mounts.find(&Method::GET, "/orders/%FE").one().is_some());
    }
}

#[test]
fn existing_addresses_are_compared_like_new_ones() {
    for edition in EDITIONS {
        let document = conformant(&orders(edition));
        let mounts = Mounts::new(&document, ["picked", "put"]).unwrap();
        let target = |method: &str, path: &str, operation: &str| Target {
            method: method.into(),
            path: path.into(),
            owner: "shop".into(),
            operation: operation.into(),
            except: vec![],
            reserved: vec![],
        };
        // GET for the fixed path never reaches this mount, and PUT does.
        let mut expected = ["GET", "PUT"].map(|it| target(it, "/shop/orders/{id}", "use"));
        expected[0].reserved = vec!["/shop/orders/recent".to_owned()];
        let now = mounts.targets("/shop", "shop");
        assert_eq!(now, expected);
        for (method, changed) in [("GET", 0), ("PUT", 1)] {
            let was = target(method, "/shop/orders/recent", "recent");
            let same = |a: &Target, b: &Target| a.operation == b.operation;
            assert_eq!(reassigned(&[was], &now, same).len(), changed, "{method}");
        }

        let place = Place::at("GET", "/orders/{id}");
        let new = Exposures::new(&document, [("use", place)], &[]).unwrap();
        for (at, found) in [("/shop", 1), ("/other", 0)] {
            let sets = [("/shop", Set::from(&mounts)), (at, Set::from(&new))];
            assert_eq!(clashes(&sets, &[]).len(), found, "{at}");
        }
        let own = [("PUT", "/shop/orders/x"), ("POST", "/shop/orders/x")];
        assert_eq!(clashes(&[("/shop", &mounts)], &own).len(), 1);
    }
}

#[test]
fn a_response_header_that_callers_may_count_on_is_not_left_out_in_silence() {
    for edition in EDITIONS {
        for (needed, name) in [(true, "ETag"), (false, "ETag"), (true, "content-type")] {
            let mut ok = content(json!({"type":"object"}));
            ok["headers"] = json!({(name):{"required":needed,"schema":text()}});
            let raw = answering(edition, json!({"200":ok}));
            if needed && name == "ETag" {
                let why = refused(&raw, picked());
                assert!(why.contains("response header ETag"), "{why}");
            } else {
                assert_eq!(noted(&mount(&raw, picked()), &["ETag"]), name == "ETag");
            }
        }
    }
}

#[test]
fn every_reason_is_given_at_once() {
    for edition in EDITIONS {
        let target = plain(json!([
            parameter("a", "query", text()),
            required(parameter("b", "query", text()))
        ]));
        let map = json!({"query":{"d":"x"}});
        let mut raw = bound(edition, "get", "/a", target, map);
        raw["operations"]["use"]["input"] = object(json!({"x":text()}), &["x"]);
        let why = refused(&raw, picked());
        for part in [
            "a in the query",
            "requires b in the query",
            "no parameter d in the query",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
    }
}

#[test]
fn a_binding_is_named_by_its_key_or_with_the_authors_decisions() {
    let mut raw = bound(EDITIONS[0], "get", "/a", plain(json!([])), json!({}));
    raw["operations"]["use"]["input"] = false.into();
    let document: ConformantDocument = conformant(&raw);
    assert!(Mounts::new(&document, ["picked"]).is_ok());
    assert!(Mounts::new(&document, vec!["picked".to_owned()]).is_ok());
    assert!(Mounts::new(&document, [picked()]).is_ok());
}

/// A cookie is read by its name. A client can send the field as several lines, and every
/// other cookie of the site stands there too.
#[tokio::test]
async fn a_cookie_that_the_binding_maps_is_a_member() {
    for edition in EDITIONS {
        let target = plain(json!([
            required(parameter("theme", "cookie", text())),
            parameter("size", "cookie", json!({"type":"integer"}))
        ]));
        let map = json!({"cookie":{"theme":"theme","size":"size"}});
        let mut raw = bound(edition, "get", "/a", target, map);
        raw["operations"]["use"]["input"] = object(
            json!({"theme":text(),"size":{"type":"integer"}}),
            &["theme"],
        );
        for given in [
            r#"{"size":3,"theme":"dark; blue=1"}"#,
            r#"{"theme":"\u00e9"}"#,
        ] {
            let got = travels(&raw, picked(), Some(given)).await.unwrap();
            let want = JsonValue::parse(given).unwrap();
            let got = JsonValue::parse(got.unwrap()).unwrap();
            assert_eq!(got.semantic_eq(&want), Some(true), "{got:?}");
        }
        let mounts = mount(&raw, picked());
        let ask = |lines: &[&str]| {
            let start = Request::get("/shop/a");
            let add = |ask: http::request::Builder, line: &&str| ask.header(header::COOKIE, *line);
            lines.iter().fold(start, add)
        };
        let good = by_hand(&mounts, ask(&["site=1; theme=dark", "size=3"]), b"");
        assert_eq!(good.unwrap().unwrap(), r#"{"size":3,"theme":"dark"}"#);
        for (lines, name) in [
            (vec!["site=1"], "theme"),
            (vec!["theme=a", "theme=SECRET"], "theme"),
            (vec!["theme=a; size=SECRET"], "size"),
        ] {
            bad(by_hand(&mounts, ask(&lines), b""), At::Cookie, name);
        }
    }
}

/// OA31-072 sends such a header parameter as supplied, so its member is the whole field.
#[test]
fn a_header_parameter_named_cookie_has_every_line_of_the_field() {
    for edition in EDITIONS {
        let target = plain(json!([parameter("Cookie", "header", text())]));
        let map = json!({"header":{"Cookie":"all"}});
        let mut raw = bound(edition, "get", "/a", target, map);
        raw["operations"]["use"]["input"] = object(json!({"all":text()}), &["all"]);
        let mounts = mount(&raw, picked());
        for (lines, all) in [
            (vec!["a=1"], "a=1"),
            (vec!["a=1; b=2", "c=3"], "a=1; b=2; c=3"),
        ] {
            let start = Request::get("/shop/a");
            let ask = lines
                .iter()
                .fold(start, |ask, line| ask.header(header::COOKIE, *line));
            let got = by_hand(&mounts, ask, b"").unwrap().unwrap();
            assert_eq!(got, json!({"all":all}).to_string());
        }
    }
}

/// An object in this style has a cookie for each of its members (OpenAPI 3.2).
#[test]
fn the_cookies_of_an_object_that_is_not_mapped_are_noticed() {
    let mut one = parameter("look", "cookie", object(json!({"theme":text()}), &[]));
    one["style"] = "cookie".into();
    let mut raw = bound(EDITIONS[1], "get", "/a", plain(json!([one])), json!({}));
    raw["operations"]["use"]["input"] = false.into();
    let mounts = mount(&raw, picked().accept(Loss::Parameters));
    let ask = |field: &str| Request::get("/shop/a").header(header::COOKIE, field);
    bad(
        by_hand(&mounts, ask("theme=SECRET"), b""),
        At::Cookie,
        "theme",
    );
    assert_eq!(by_hand(&mounts, ask("site=1"), b"").unwrap(), None);
}

#[tokio::test]
async fn an_object_or_json_in_a_parameter_comes_back_as_it_was_given() {
    for edition in EDITIONS {
        let filter = object(json!({"min":{"type":"integer"},"tag":text()}), &["min"]);
        let mut deep = parameter("filter", "query", filter.clone());
        deep["style"] = "deepObject".into();
        deep["explode"] = true.into();
        let apart = parameter("filter", "query", filter.clone());
        let mut coded = json!({"name":"filter","in":"query"});
        coded["content"] = json!({"application/json":{"schema":filter}});
        for (one, sent) in [
            (deep, "filter[min]=1&filter[tag]=x"),
            (apart, "min=1&tag=x"),
            (coded, "filter=%7B%22tag%22%3A%22x%22%2C%22min%22%3A1%7D"),
        ] {
            let map = json!({"query":{"filter":"filter"}});
            let mut raw = bound(edition, "get", "/a", plain(json!([one])), map);
            raw["operations"]["use"]["input"] = object(json!({"filter":filter}), &[]);
            let given = r#"{"filter":{"min":1,"tag":"x"}}"#;
            let how = || picked().accept(Loss::NoInput);
            let got = travels(&raw, how(), Some(given)).await.unwrap();
            let same = |got: Option<String>| {
                serde_json::from_str::<Value>(&got.unwrap()).unwrap()
                    == serde_json::from_str::<Value>(given).unwrap()
            };
            assert!(same(got));

            // As a constant it is the one value that arrives there.
            raw["operations"]["use"]["input"] = false.into();
            raw["bindings"]["picked"]["data"]["input"]["query"]["filter"] =
                json!({"const":{"tag":"x","min":1}});
            assert_eq!(travels(&raw, picked(), None).await, Ok(None));
            let mounts = mount(&raw, picked());
            let ask = |query: &str| Request::get(format!("/shop/a?{query}"));
            assert_eq!(by_hand(&mounts, ask(sent), b"").unwrap(), None);
            let other = sent.replace('x', "SECRET");
            bad(
                by_hand(&mounts, ask(&other), b""),
                At::Query,
                "filter in the query",
            );
        }
    }
}

/// OA31-063: under JSON null is a value like every other.
#[tokio::test]
async fn a_null_in_json_is_sent_and_so_it_is_checked() {
    for edition in EDITIONS {
        let one = json!({"name":"v","in":"query","content":{"application/json":{}}});
        let map = json!({"query":{"v":{"const":null}}});
        let mut raw = bound(edition, "get", "/a", plain(json!([one])), map);
        raw["operations"]["use"]["input"] = false.into();
        assert_eq!(travels(&raw, picked(), None).await, Ok(None));
        let mounts = mount(&raw, picked());
        bad(
            by_hand(&mounts, Request::get("/shop/a"), b""),
            At::Query,
            "v",
        );
    }
}

/// An object can give each of its members a pair of its own, and so one with a key's name.
#[test]
fn an_object_that_takes_a_member_with_the_name_of_a_key_is_refused() {
    for edition in EDITIONS {
        let source = |member: &str, others: Option<Value>| {
            let mut filter = object(json!({(member):text()}), &[member]);
            match others {
                Some(others) => filter["additionalProperties"] = others,
                None => {
                    let map = filter.as_object_mut().unwrap();
                    map.remove("additionalProperties");
                }
            }
            let one = required(parameter("filter", "query", filter.clone()));
            let map = json!({"query":{"filter":"filter"}});
            let mut raw = bound(edition, "get", "/a", plain(json!([one])), map);
            raw["operations"]["use"]["input"] = object(json!({"filter":filter}), &["filter"]);
            api(&mut raw)["components"]["securitySchemes"]["login"] =
                json!({"type":"apiKey","in":"query","name":"api_key"});
            api(&mut raw)["security"] = json!([{"login":[]}]);
            raw
        };
        let closed = || Some(false.into());
        for raw in [source("api_key", closed()), source("kind", Some(text()))] {
            let why = refused(&raw, picked());
            for part in ["filter is an object", "api_key", "security scheme login"] {
                assert!(why.contains(part), "{why}");
            }
        }
        // Nothing here takes a member that the schema neither names nor types, so a pair of
        // the key's name is the key.
        for (others, open) in [(closed(), false), (None, true), (Some(true.into()), true)] {
            let mounts = mount(&source("kind", others), picked());
            let named = noted(&mounts, &["filter is an object", "api_key", "login"]);
            assert_eq!(named, open, "{:?}", mounts.notes());
            let one = mounts.find(&Method::GET, "/a").one().unwrap();
            let ask = |query: &str| Request::get(format!("/shop/a?{query}"));
            let sent = "kind=x&api_key=K";
            let got = by_hand(&mounts, ask(sent), b"").unwrap().unwrap();
            assert_eq!(got, r#"{"filter":{"kind":"x"}}"#);
            let keys = one.query_keys(&get(Method::GET, &format!("/shop/a?{sent}")));
            assert_eq!(keys, [("login", "K".to_owned())]);
            for (query, name) in [
                ("kind=x&api_key=SECRET&api_key=K", "api_key"),
                ("kind=x&other=SECRET", "a parameter that is not there"),
            ] {
                bad(by_hand(&mounts, ask(query), b""), At::Query, name);
            }
        }
    }
}

/// `in: querystring` is new in OpenAPI 3.2. The one value is the whole query.
#[tokio::test]
async fn a_whole_query_is_a_member_a_constant_or_named() {
    let mut one = json!({"name":"filter","in":"querystring"});
    one["content"] = json!({"application/json":{}});
    let map = json!({"querystring":{"filter":"filter"}});
    let mut raw = bound(EDITIONS[1], "get", "/a", plain(json!([one])), map);
    raw["operations"]["use"]["input"] = object(json!({"filter":{}}), &[]);
    let how = || picked().accept(Loss::NoInput);
    for given in [
        r#"{"filter":{"a":[1,null]}}"#,
        r#"{"filter":null}"#,
        r#"{"filter":"a=b&c"}"#,
    ] {
        let got = travels(&raw, how(), Some(given)).await.unwrap();
        assert_eq!(got.unwrap(), given);
    }

    // A key in the query would stand where the value does (OA32-014).
    let mut keyed = raw.clone();
    api(&mut keyed)["components"]["securitySchemes"]["login"] =
        json!({"type":"apiKey","in":"query","name":"api_key"});
    api(&mut keyed)["security"] = json!([{}, {"login":[]}]);
    let why = refused(&keyed, how());
    for part in ["filter", "whole query", "security scheme login", "api_key"] {
        assert!(why.contains(part), "{why}");
    }
    api(&mut keyed)["paths"]["/a"]["get"]["parameters"][0]["required"] = true.into();
    let mounts = mount(&keyed, how());
    assert!(
        noted(&mounts, &["no caller can use", "login", "api_key"]),
        "{:?}",
        mounts.notes()
    );
    let ask = Request::get("/shop/a?api_key=SECRET");
    bad(by_hand(&mounts, ask, b""), At::Query, "the query");

    raw["operations"]["use"]["input"] = false.into();
    let slot = &mut raw["bindings"]["picked"]["data"]["input"];
    slot["querystring"]["filter"] = json!({"const":[1]});
    assert_eq!(travels(&raw, picked(), None).await, Ok(None));

    raw["bindings"]["picked"]["data"]["input"] = json!({});
    assert!(refused(&raw, picked()).contains("filter in the querystring"));
    let mounts = mount(&raw, picked().accept(Loss::Parameters));
    for query in ["?SECRET", "?"] {
        let ask = Request::get(format!("/shop/a{query}"));
        bad(by_hand(&mounts, ask, b""), At::Query, "filter");
    }
    assert_eq!(
        by_hand(&mounts, Request::get("/shop/a"), b"").unwrap(),
        None
    );
}

/// OA31-091: a literal pair of the Paths key is sent with every call, and supplies the
/// parameter or the key of its name.
#[tokio::test]
async fn a_query_in_the_paths_key_belongs_to_the_address() {
    for edition in EDITIONS {
        let target = plain(json!([
            required(parameter("view", "query", text())),
            required(parameter("tag", "query", text()))
        ]));
        let map = json!({"query":{"tag":"tag"}});
        let mut raw = bound(edition, "get", "/orders?view=all", target, map);
        raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
        let given = r#"{"tag":"a"}"#;
        let got = travels(&raw, picked(), Some(given)).await;
        assert_eq!(got.unwrap().unwrap(), given);
        let mounts = mount(&raw, picked());
        for query in ["tag=a", "view=SECRET&tag=a"] {
            let ask = Request::get(format!("/shop/orders?{query}"));
            bad(by_hand(&mounts, ask, b""), At::Query, "this address fixes");
        }
        let mut both = raw.clone();
        both["bindings"]["picked"]["data"]["input"]["query"]["view"] = "tag".into();
        let why = refused(&both, picked());
        assert!(
            why.contains("view in the query, and the path fixes"),
            "{why}"
        );

        // Without a parameter of its name such a pair only stands in the way of a key.
        let list = &mut api(&mut raw)["paths"]["/orders?view=all"]["get"]["parameters"];
        list.as_array_mut().unwrap().remove(0);
        api(&mut raw)["components"]["securitySchemes"]["login"] =
            json!({"type":"apiKey","in":"query","name":"view"});
        api(&mut raw)["security"] = json!([{}, {"login":[]}]);
        let mounts = mount(&raw, picked());
        assert!(
            noted(&mounts, &["no caller can use", "login", "view"]),
            "{:?}",
            mounts.notes()
        );
        let one = mounts.find(&Method::GET, "/orders").one().unwrap();
        let sent = get(Method::GET, "/shop/orders?view=all&tag=a");
        assert_eq!(one.query_keys(&sent), []);
    }
}

/// `allowReserved` sends `%2F` as it is, so a server reads another text.
#[tokio::test]
async fn a_constant_with_an_escape_is_refused_where_escapes_are_sent_as_they_are() {
    for edition in EDITIONS {
        let mut one = parameter("v", "query", text());
        one["allowReserved"] = true.into();
        let map = json!({"query":{"v":{"const":"a/b"}}});
        let mut raw = bound(edition, "get", "/a", plain(json!([one])), map);
        raw["operations"]["use"]["input"] = false.into();
        assert_eq!(travels(&raw, picked(), None).await, Ok(None));
        raw["bindings"]["picked"]["data"]["input"]["query"]["v"] = json!({"const":"a%2Fb"});
        let why = refused(&raw, picked());
        assert!(why.contains("allowReserved"), "{why}");
        // A percent sign alone is encoded, and arrives.
        raw["bindings"]["picked"]["data"]["input"]["query"]["v"] = json!({"const":"5%"});
        assert_eq!(travels(&raw, picked(), None).await, Ok(None));
    }
}

/// Several parts of a binding can write to one field of the request. Such a binding is refused
/// for the stated reason, or the input arrives as it was given.
async fn arrives_or_is_refused(raw: &Value, given: &str, reason: Option<&str>) {
    match (Mounts::new(&conformant(raw), ["picked"]), reason) {
        (Err(why), Some(reason)) => {
            let found = why.iter().any(|why| why.message.contains(reason));
            assert!(found, "{reason}: {why:?}");
        }
        (Ok(_), None) => {
            let got = travels(raw, picked(), Some(given)).await.unwrap().unwrap();
            let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
            assert_eq!(read(&got), read(given));
        }
        (Ok(_), Some(reason)) => {
            let got = travels(raw, picked(), Some(given)).await;
            panic!("mounted, and {given} arrives as {got:?}, without the refusal {reason}");
        }
        (Err(why), None) => panic!("{why:?}"),
    }
}

/// OA31-072 puts the cookies behind the value of a header parameter named `Cookie`, in the one
/// field. That value can hold a cookie of the same name.
#[tokio::test]
async fn the_whole_cookie_field_does_not_stand_beside_a_cookie_of_the_binding() {
    let reason = "the mapped Cookie header, so the original input is ambiguous";
    for edition in EDITIONS {
        let build = |cookie: Value| {
            let target = plain(json!([
                required(parameter("Cookie", "header", text())),
                parameter("theme", "cookie", text())
            ]));
            let map = json!({"header":{"cookie":"all"},"cookie":cookie});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"all":text()}), &["all"]);
            raw
        };
        let mut member = build(json!({"theme":"theme"}));
        member["operations"]["use"]["input"] =
            object(json!({"all":text(),"theme":text()}), &["all", "theme"]);
        let both = r#"{"all":"a=1","theme":"dark"}"#;
        arrives_or_is_refused(&member, both, Some(reason)).await;
        let all = r#"{"all":"a=1; theme=x"}"#;
        let constant = build(json!({"theme":{"const":"dark"}}));
        arrives_or_is_refused(&constant, all, Some(reason)).await;
        // The adapter sends nothing for this one, and an unfilled cookie is not sent at all.
        arrives_or_is_refused(&build(json!({"theme":{"const":null}})), all, None).await;
        arrives_or_is_refused(&build(json!({})), all, None).await;
    }
}

/// A cookie key adds a pair of its own, which cannot hold another. A header key named `Cookie`
/// is the whole field, and can.
#[tokio::test]
async fn a_mapped_cookie_stands_beside_a_cookie_key_and_not_beside_a_key_of_the_whole_field() {
    for edition in EDITIONS {
        for (at, name, key, reason) in [
            ("cookie", "sid", "K=theme=x", None),
            (
                "header",
                "cOOkie",
                "theme=x",
                Some("the whole Cookie header"),
            ),
        ] {
            let target = plain(json!([parameter("theme", "cookie", text())]));
            let map = json!({"cookie":{"theme":"theme"}});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"theme":text()}), &[]);
            api(&mut raw)["components"]["securitySchemes"]["login"] =
                json!({"type":"apiKey","in":at,"name":name});
            api(&mut raw)["security"] = json!([{"login":[]}]);
            let how = || picked().accept(Loss::NoInput);
            if let Some(reason) = reason {
                let why = refused(&raw, how());
                assert!(why.contains(reason) && why.contains("login"), "{why}");
                continue;
            }
            let context = json!({"credentials":{"https://shop.example":{"login":key}}});
            let context = JsonValue::parse(context.to_string()).unwrap();
            for given in [r#"{"theme":"dark"}"#, "{}"] {
                let host = Host::mounted(mount(&raw, how()), Gives::One(None));
                let login = Context::new(context.clone().try_into().unwrap()).unwrap();
                let document = conformant(&raw);
                let seen = call_with(&host, &document, "picked", Some(given), Some(login)).await;
                assert_eq!(seen.error, None);
                let (_, input) = host.reached.lock().unwrap().pop().unwrap();
                assert_eq!(input.unwrap().text(), given);
            }
        }
    }
}

/// The adapter writes these fields itself, or its host does.
#[test]
fn a_field_that_the_request_states_itself_is_no_member() {
    for edition in EDITIONS {
        for name in [
            "Accept",
            "Content-Type",
            "Authorization",
            "Accept-Encoding",
            "Content-Length",
            "Content-Encoding",
            "Host",
        ] {
            let target = plain(json!([parameter(name, "header", text())]));
            let map = json!({"header":{(name):"it"}});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"it":text()}), &[]);
            raw["sources"]["api"]["data"]["document"]["security"] = json!([{"login":[]}]);
            raw["sources"]["api"]["data"]["document"]["components"]["securitySchemes"]["login"] =
                json!({"type":"http","scheme":"bearer"});
            let accept = |how: Mount, loss: &Loss| how.accept(*loss);
            let why = refused(&raw, ALL.iter().fold(picked(), accept));
            assert!(why.contains(name), "{name}: {why}");
        }
    }
}

/// OA31-111 sends the text as supplied, and OA31-112 leaves any other text to the caller's HTTP.
/// Every server sees that field so.
#[tokio::test]
async fn a_user_agent_can_be_a_text_that_the_caller_did_not_give() {
    for edition in EDITIONS {
        for needed in [&["agent"][..], &[]] {
            let target = plain(json!([parameter("User-Agent", "header", text())]));
            let map = json!({"header":{"User-Agent":"agent"}});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"agent":text()}), needed);
            let how = || picked().accept(Loss::NoInput);
            let given = r#"{"agent":"mine/1"}"#;
            let got = travels(&raw, how(), Some(given)).await;
            assert_eq!(got.unwrap().unwrap(), given);
            let mounts = mount(&raw, how());
            let said = noted(&mounts, &["User-Agent", "agent", "gave none"]);
            assert_eq!(said, needed.is_empty(), "{:?}", mounts.notes());
        }
    }
}

/// OA32-014: no pair can stand beside a value that is the whole query.
#[tokio::test]
async fn a_whole_query_does_not_stand_beside_a_query_of_the_paths_key() {
    let one = json!({"name":"filter","in":"querystring","required":true,
        "content":{"text/plain":{"schema":text()}}});
    let map = json!({"querystring":{"filter":"filter"}});
    let mut raw = bound(EDITIONS[1], "get", "/a?view=all", plain(json!([one])), map);
    raw["operations"]["use"]["input"] = object(json!({"filter":text()}), &["filter"]);
    arrives_or_is_refused(&raw, r#"{"filter":"x"}"#, Some("view")).await;
}

/// A caller that has this text for the security scheme `login`.
fn login(text: &str) -> Option<Context> {
    let context = json!({"credentials":{"https://shop.example":{"login":text}}});
    let context = JsonValue::parse(context.to_string()).unwrap();
    Some(Context::new(context.try_into().unwrap()).unwrap())
}
/// What arrives from a caller that has a login.
async fn signed(raw: &Value, how: Mount, given: &str) -> String {
    signed_with("K", raw, how, given).await
}
async fn signed_with(key: &str, raw: &Value, how: Mount, given: &str) -> String {
    let host = Host::mounted(mount(raw, how), Gives::One(None));
    let seen = call_with(&host, &conformant(raw), "picked", Some(given), login(key)).await;
    assert_eq!(seen.error, None);
    let (_, input) = host.reached.lock().unwrap().pop().unwrap();
    input.unwrap().text().into_owned()
}

#[tokio::test]
async fn a_name_that_somebody_takes_is_no_unfilled_parameter() {
    for edition in EDITIONS {
        let given = r#"{"it":"5"}"#;
        let how = || picked().accept(Loss::Parameters);
        let build = |unfilled: Value, name: &str| {
            let target = plain(json!([unfilled, parameter(name, "query", text())]));
            let map = json!({"query":{(name):"it"}});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"it":text()}), &["it"]);
            raw
        };
        let raw = build(parameter("page", "query", text()), "page[size]");
        assert_eq!(
            travels(&raw, how(), Some(given)).await.unwrap().unwrap(),
            given
        );
        let mounts = mount(&raw, how());
        for query in ["page=SECRET", "page%5Bx%5D=SECRET"] {
            let ask = Request::get(format!("/shop/a?page%5Bsize%5D=5&{query}"));
            bad(by_hand(&mounts, ask, b""), At::Query, "page in the query");
        }
        // No name can be both, so nothing is said.
        assert!(!noted(&mounts, &["is not refused"]), "{:?}", mounts.notes());

        // Each member of this object has a name of its own, and others have the same names.
        let filter = object(json!({"api_key":text(),"limit":text(),"tag":text()}), &[]);
        let mut raw = build(parameter("filter", "query", filter), "limit");
        api(&mut raw)["components"]["securitySchemes"]["login"] =
            json!({"type":"apiKey","in":"query","name":"api_key"});
        api(&mut raw)["security"] = json!([{"login":[]}]);
        assert_eq!(signed(&raw, how(), given).await, given);
        let ask = Request::get("/shop/a?limit=5&api_key=K&tag=SECRET");
        let mounts = mount(&raw, how());
        bad(by_hand(&mounts, ask, b""), At::Query, "tag");
        let both = ["limit in the query", "parameter filter,", "read as it,"];
        assert!(noted(&mounts, &both), "{:?}", mounts.notes());

        // A constant is no member, and only its own value is taken.
        let map = json!({"query":{"limit":{"const":"5"}}});
        raw["bindings"]["picked"]["data"]["input"] = map;
        raw["operations"]["use"]["input"] = false.into();
        let mounts = mount(&raw, how());
        let both = [
            "limit in the query",
            "parameter filter,",
            "binding's constant",
        ];
        assert!(noted(&mounts, &both), "{:?}", mounts.notes());
        for (query, taken) in [("limit=5&api_key=K", true), ("limit=6&api_key=K", false)] {
            let ask = Request::get(format!("/shop/a?{query}"));
            assert_eq!(by_hand(&mounts, ask, b"").is_ok(), taken);
        }
    }
}

/// A caller of the binding means the member, and a caller who follows the source alone can mean
/// the parameter. The request does not say which.
#[tokio::test]
async fn a_name_that_can_be_an_unfilled_parameter_or_a_part_of_a_member_is_noted() {
    let any = json!({"type":"object","additionalProperties":text()});
    let only = |name: &str| json!({"type":"object","properties":{(name):text()},"additionalProperties":false});
    let quiet = |name: &str| json!({"type":"object","properties":{(name):text()}});
    let two = json!({"type":"object","properties":{"limit":{"type":["string","null"]}},
        "additionalProperties":false});
    let mixed = json!({"type":["string","object"],"properties":{"n":text()},
        "additionalProperties":false});
    let patterns = json!({"type":"object","patternProperties":{"^l":text()},
        "additionalProperties":false});
    let (form, deep) = ("form", "deepObject");
    let mut wrong = vec![];
    for edition in EDITIONS {
        // The unfilled one, the mapped one with a value for it, and what the request can hold.
        for (left, taken, given, name) in [
            (
                ("page", form, text()),
                ("filter", form, any.clone()),
                r#"{"page":"2"}"#,
                "page",
            ),
            (
                ("page[size]", form, text()),
                ("page", deep, any.clone()),
                r#"{"size":"2"}"#,
                "page[size]",
            ),
            (
                ("page[size]", form, text()),
                ("page", deep, only("n")),
                r#"{"n":"2"}"#,
                "",
            ),
            (
                ("page", form, text()),
                ("filter", form, quiet("n")),
                r#"{"n":"2"}"#,
                "",
            ),
            (
                ("filter", form, quiet("n")),
                ("limit", form, text()),
                r#""2""#,
                "limit",
            ),
            (
                ("filter", form, only("n")),
                ("limit", form, text()),
                r#""2""#,
                "",
            ),
            (
                ("filter", form, two.clone()),
                ("limit", form, text()),
                r#""2""#,
                "limit",
            ),
            (
                ("filter", form, quiet("n")),
                ("more", form, any.clone()),
                r#"{"z":"2"}"#,
                "n or any other name",
            ),
            (
                ("page", form, mixed.clone()),
                ("more", form, any.clone()),
                r#"{"z":"2"}"#,
                "n or page",
            ),
            (
                ("filter", form, patterns.clone()),
                ("limit", form, text()),
                r#""2""#,
                "limit",
            ),
            (
                ("filter", form, json!({})),
                ("limit", form, text()),
                r#""2""#,
                "limit",
            ),
            (
                ("filter", form, json!({"additionalProperties":text()})),
                ("limit", form, text()),
                r#""2""#,
                "limit",
            ),
            (
                ("filter", form, any.clone()),
                ("more", form, any.clone()),
                r#"{"z":"2"}"#,
                "any other name",
            ),
            (
                ("page", deep, quiet("n")),
                ("page[size]", form, text()),
                r#""2""#,
                "page[size]",
            ),
            (
                ("page", deep, only("n")),
                ("page[size]", form, text()),
                r#""2""#,
                "",
            ),
        ] {
            let build = |(name, style, schema): (&str, &str, Value)| {
                let mut one = parameter(name, "query", schema);
                one["style"] = style.into();
                one["explode"] = true.into();
                one
            };
            let map = json!({"query":{(taken.0):"it"}});
            let schema = taken.2.clone();
            let target = plain(json!([build(left.clone()), required(build(taken))]));
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"it":schema}), &["it"]);
            let row = format!("{edition:?} {} beside {given}, {name:?}", left.0);
            let how = || picked().accept(Loss::Parameters);
            let mounts = match Mounts::new(&conformant(&raw), [how()]) {
                Ok(mounts) => mounts,
                Err(why) => {
                    wrong.push(format!("{row} is refused: {why:?}"));
                    continue;
                }
            };
            let place = format!("{name} in the query");
            let unfilled = format!("parameter {},", left.0);
            let read = "read as it, and is not refused";
            if noted(&mounts, &[&place, &unfilled, read]) == name.is_empty() {
                wrong.push(format!("{row} has the notes {:?}", mounts.notes()));
            }
            let given = format!(r#"{{"it":{given}}}"#);
            let got = travels(&raw, how(), Some(&given)).await;
            if got != Ok(Some(given)) {
                wrong.push(format!("{row} arrives as {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// OA31-059 reads declared shapes through references and combinations.
#[tokio::test]
async fn the_members_of_an_unfilled_parameter_are_found_wherever_its_schema_names_them() {
    let pair = json!({"type":"object","properties":{"limit":text(),"tag":text()},
        "additionalProperties":false});
    let named = |name: &str| json!({"$ref":format!("#/components/schemas/{name}")});
    let mut wrong = vec![];
    for edition in EDITIONS {
        for (row, schema) in [
            ("in place", pair.clone()),
            ("a reference", named("Pair")),
            ("two references", named("Alias")),
            (
                "beside a reference",
                json!({"type":"object","$ref":"#/components/schemas/Pair"}),
            ),
            (
                "allOf",
                json!({"allOf":[named("Pair"),{"required":["tag"]}]}),
            ),
            ("or null", json!({"anyOf":[named("Pair"),{"type":"null"}]})),
            ("oneOf", json!({"oneOf":[text(),named("Alias")]})),
            (
                "not evaluated",
                json!({"allOf":[named("Pair")],"unevaluatedProperties":false}),
            ),
            ("a circle", named("Circle")),
        ] {
            let one = parameter("filter", "query", schema);
            let target = plain(json!([one, required(parameter("limit", "query", text()))]));
            let map = json!({"query":{"limit":"it"}});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"it":text()}), &["it"]);
            api(&mut raw)["components"]["schemas"] = json!({"Pair":pair,"Alias":named("Pair"),
                "Circle":{"anyOf":[named("Circle"),{"allOf":[named("Alias"),named("Pair")]}]}});
            let how = || picked().accept(Loss::Parameters);
            let mounts = mount(&raw, how());
            let both = ["limit in the query", "parameter filter,", "read as it,"];
            if !noted(&mounts, &both) {
                wrong.push(format!(
                    "{edition:?} {row} has the notes {:?}",
                    mounts.notes()
                ));
            }
            // The other member has nobody else, and is not dropped.
            let ask = Request::get("/shop/a?limit=2&tag=SECRET");
            match by_hand(&mounts, ask, b"") {
                Err(why) if why.to_string().contains("tag in the query") => {}
                other => wrong.push(format!("{edition:?} {row} with tag gives {other:?}")),
            }
            let given = r#"{"it":"2"}"#;
            let got = travels(&raw, how(), Some(given)).await;
            if got != Ok(Some(given.into())) {
                wrong.push(format!("{edition:?} {row} arrives as {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What is not known of a schema is said, also where it only leads round in a circle.
#[test]
fn an_unfilled_parameter_of_an_unknown_shape_is_noted_as_open() {
    let named = |name: &str| json!({"$ref":format!("#/components/schemas/{name}")});
    let away = json!({"$ref":"https://else.example/s.json"});
    for edition in EDITIONS {
        for other in [
            json!({"allOf":[named("A")]}),
            json!({"anyOf":[named("A"),away]}),
        ] {
            let one = parameter("filter", "query", named("A"));
            let target = plain(json!([one, parameter("limit", "query", text())]));
            let map = json!({"query":{"limit":"it"}});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"it":text()}), &["it"]);
            api(&mut raw)["components"]["schemas"] = json!({"A":named("B"),"B":other});
            let mounts = mount(&raw, picked().accept(Loss::Parameters));
            for parts in [
                [
                    "filter in the query",
                    "members which the source does not name",
                ],
                ["limit in the query", "parameter filter,"],
            ] {
                assert!(noted(&mounts, &parts), "{edition:?} {:?}", mounts.notes());
            }
        }
    }
}

/// The adapter asks for an `arrayFormat` where a declared shape has a nested value, also for a
/// parameter that the binding does not fill (OA31-059).
#[tokio::test]
async fn an_array_format_for_an_unfilled_parameter_mounts() {
    for edition in EDITIONS {
        let nested = json!({"type":"object","properties":{"in":{"type":"object",
            "properties":{"n":text()}}}});
        let target = plain(json!([
            parameter("filter", "query", nested),
            required(parameter("limit", "query", text()))
        ]));
        let map = json!({"query":{"limit":"it"}});
        let mut raw = bound(edition, "get", "/a", target, map);
        raw["operations"]["use"]["input"] = object(json!({"it":text()}), &["it"]);
        let how = || picked().accept(Loss::Parameters);
        let given = r#"{"it":"2"}"#;
        let refuses = ["refuses every call", "array-format-unusable"];

        // Without it nobody can call the binding with the adapter, and another client can.
        let mounts = mount(&raw, how());
        assert!(noted(&mounts, &refuses), "{:?}", mounts.notes());
        let got = by_hand(&mounts, Request::get("/shop/a?limit=2"), b"");
        assert_eq!(got.unwrap().unwrap(), given);

        raw["bindings"]["picked"]["data"]["arrayFormat"] = json!({"query":{"filter":"brackets"}});
        let mounts = mount(&raw, how());
        assert!(!noted(&mounts, &refuses[..1]), "{:?}", mounts.notes());
        let got = travels(&raw, how(), Some(given)).await;
        assert_eq!(got, Ok(Some(given.into())));

        // For a parameter that is read here it would say another form.
        for other in [
            json!({"query":{"filter":"brackets","limit":"brackets"}}),
            json!({"query":{"nobody":"brackets"}}),
            json!({"query":{"filter":"brackets"},"body":{"n":"brackets"}}),
            json!({"query":"brackets"}),
            json!("brackets"),
        ] {
            raw["bindings"]["picked"]["data"]["arrayFormat"] = other;
            let why = refused(&raw, how());
            assert!(why.contains("arrayFormat"), "{why}");
        }
    }
}

/// OA31-072: such a key is the whole field, and nobody can say whose a cookie in it is.
#[tokio::test]
async fn a_cookie_in_a_key_that_is_the_whole_field_is_not_refused() {
    for edition in EDITIONS {
        for filled in [json!({}), json!({"theme":{"const":null}})] {
            let target = plain(json!([
                parameter("tag", "query", text()),
                parameter("theme", "cookie", text())
            ]));
            let map = json!({"query":{"tag":"tag"},"cookie":filled});
            let mut raw = bound(edition, "get", "/a", target, map);
            raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
            api(&mut raw)["components"]["securitySchemes"]["login"] =
                json!({"type":"apiKey","in":"header","name":"Cookie"});
            api(&mut raw)["security"] = json!([{"login":[]}]);
            let how = || picked().accept(Loss::Parameters);
            let given = r#"{"tag":"a"}"#;
            assert_eq!(signed_with("theme=x", &raw, how(), given).await, given);
            let mounts = mount(&raw, how());
            let said = noted(
                &mounts,
                &["login", "whole Cookie header", "theme", "not refused"],
            );
            assert!(said, "{:?}", mounts.notes());
        }
    }
}

/// A constant that is sent as nothing cannot be confused with anything.
#[tokio::test]
async fn a_constant_of_null_stands_beside_whatever_else_has_its_place() {
    for edition in EDITIONS {
        let target = plain(json!([
            parameter("Cookie", "header", text()),
            parameter("theme", "cookie", text())
        ]));
        let map = json!({"header":{"Cookie":{"const":null}},"cookie":{"theme":"theme"}});
        let mut raw = bound(edition, "get", "/a", target, map);
        raw["operations"]["use"]["input"] = object(json!({"theme":text()}), &["theme"]);
        arrives_or_is_refused(&raw, r#"{"theme":"dark"}"#, None).await;

        for (at, name) in [("header", "X-Key"), ("query", "key"), ("cookie", "sid")] {
            let target = plain(json!([
                parameter(name, at, text()),
                required(parameter("it", "path", text()))
            ]));
            let map = json!({(at):{(name):{"const":null}},"path":{"it":"it"}});
            let mut raw = bound(edition, "get", "/{it}", target, map);
            raw["operations"]["use"]["input"] = object(json!({"it":text()}), &["it"]);
            api(&mut raw)["components"]["securitySchemes"]["login"] =
                json!({"type":"apiKey","in":at,"name":name});
            api(&mut raw)["security"] = json!([{"login":[]}]);
            let given = r#"{"it":"5"}"#;
            assert_eq!(signed(&raw, picked(), given).await, given, "{at}");
            // The login supplies it also where the source requires it (OA31-098).
            let list = &mut api(&mut raw)["paths"]["/{it}"]["get"]["parameters"];
            list[0]["required"] = true.into();
            assert_eq!(signed(&raw, picked(), given).await, given, "{at}");
            let bare = by_hand(&mount(&raw, picked()), Request::get("/shop/5"), b"");
            assert!(bare.unwrap_err().to_string().contains(name), "{at}");
        }
    }
}

#[tokio::test]
async fn a_cookie_that_somebody_takes_is_no_unfilled_parameter() {
    let look = object(json!({"sid":text(),"theme":text(),"tag":text()}), &[]);
    let mut unfilled = parameter("look", "cookie", look);
    unfilled["style"] = "cookie".into();
    let target = plain(json!([unfilled, parameter("theme", "cookie", text())]));
    let map = json!({"cookie":{"theme":"it"}});
    let mut raw = bound(EDITIONS[1], "get", "/a", target, map);
    raw["operations"]["use"]["input"] = object(json!({"it":text()}), &["it"]);
    api(&mut raw)["components"]["securitySchemes"]["login"] =
        json!({"type":"apiKey","in":"cookie","name":"sid"});
    api(&mut raw)["security"] = json!([{"login":[]}]);
    let how = || picked().accept(Loss::Parameters);
    let given = r#"{"it":"5"}"#;
    assert_eq!(signed(&raw, how(), given).await, given);
    let ask = Request::get("/shop/a").header(header::COOKIE, "theme=5; sid=K; tag=SECRET");
    bad(by_hand(&mount(&raw, how()), ask, b""), At::Cookie, "tag");
}

/// OA31-098: the alternative without the key does not cover a parameter that is required, so no
/// caller can send that request.
#[tokio::test]
async fn a_required_parameter_that_only_the_login_supplies_is_asked_for() {
    for edition in EDITIONS {
        for (at, name, place) in [
            ("query", "api_key", At::Query),
            ("header", "X-Key", At::Header),
            ("cookie", "sid", At::Cookie),
        ] {
            // Without the last alternative the login itself is missing. It is the same 400.
            for (needed, open) in [(true, true), (false, true), (true, false)] {
                let mut key = parameter(name, at, text());
                key["required"] = needed.into();
                let target = plain(json!([key, parameter("tag", "query", text())]));
                let map = json!({"query":{"tag":"tag"}});
                let mut raw = bound(edition, "get", "/a", target, map);
                raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
                api(&mut raw)["components"]["securitySchemes"]["login"] =
                    json!({"type":"apiKey","in":at,"name":name});
                let all = [json!({"login":[]}), json!({})];
                api(&mut raw)["security"] = json!(&all[..1 + usize::from(open)]);
                let given = r#"{"tag":"a"}"#;
                assert_eq!(signed(&raw, picked(), given).await, given);
                let bare = travels(&raw, picked(), Some(given)).await;
                assert_eq!(bare.is_err(), needed, "{bare:?}");
                let ask = Request::get("/shop/a?tag=a");
                let found = by_hand(&mount(&raw, picked()), ask, b"");
                match needed {
                    true => bad(found, place, name),
                    false => assert_eq!(found.unwrap().unwrap(), given),
                }
            }
        }
    }
}

/// OpenAPI objects are open where the schema says nothing. The type of such a member is not
/// known here, so it is refused, and the author is told.
#[tokio::test]
async fn the_members_that_an_open_object_does_not_name_are_noted() {
    for edition in EDITIONS {
        for (others, open) in [
            (None, true),
            (Some(true.into()), true),
            (Some(json!({"type":"object"})), true),
            (Some(text()), false),
            (Some(false.into()), false),
        ] {
            let mut filter = json!({"type":"object","properties":{"k":text()},"required":["k"]});
            if let Some(others) = others {
                filter["additionalProperties"] = others;
            }
            let mut one = required(parameter("filter", "query", filter.clone()));
            one["style"] = "deepObject".into();
            one["explode"] = true.into();
            let map = json!({"query":{"filter":"filter"}});
            let mut raw = bound(edition, "get", "/a", plain(json!([one])), map);
            raw["operations"]["use"]["input"] = object(json!({"filter":filter}), &["filter"]);
            let mounts = mount(&raw, picked());
            let said = noted(&mounts, &["filter", "only k", "answered with 400"]);
            assert_eq!(said, open, "{:?}", mounts.notes());
            let given = r#"{"filter":{"k":"1"}}"#;
            let nested = filter["additionalProperties"]["type"] == "object";
            let ask = |query: &str| Request::get(format!("/shop/a?{query}"));
            let got = by_hand(&mounts, ask("filter%5Bk%5D=1"), b"");
            assert_eq!(got.unwrap().unwrap(), given);
            if open {
                let more = ask("filter%5Bk%5D=1&filter%5Bz%5D=SECRET");
                bad(
                    by_hand(&mounts, more, b""),
                    At::Query,
                    "filter in the query",
                );
            }
            if nested {
                // The adapter does not send such an object without a word on its nested members.
                continue;
            }
            let got = travels(&raw, picked(), Some(given)).await;
            assert_eq!(got.unwrap().unwrap(), given);
            if open {
                let more = r#"{"filter":{"k":"1","z":"2"}}"#;
                assert!(travels(&raw, picked(), Some(more)).await.is_err());
            }
        }
    }
}

#[tokio::test]
async fn what_a_header_or_a_part_of_a_path_cannot_hold_is_noted() {
    let list = || json!({"type":"array","items":text(),"minItems":1});
    let whole = || object(json!({"a":text()}), &["a"]);
    let header = "header field can hold every text in it";
    for edition in EDITIONS {
        for (at, path, style, schema, given, note) in [
            ("header", "/a", "simple", list(), r#"["\u00e9"]"#, header),
            (
                "header",
                "/a",
                "simple",
                whole(),
                r#"{"a":"\u00e9"}"#,
                header,
            ),
            (
                "path",
                "/{it}",
                "simple",
                list(),
                r#"["."]"#,
                "with an empty text, . or .. as",
            ),
            (
                "path",
                "/{it}",
                "simple",
                list(),
                r#"[""]"#,
                "with an empty text, . or .. as",
            ),
            (
                "path",
                "/{it}.json",
                "simple",
                list(),
                r#"[""]"#,
                "with an empty text as",
            ),
            (
                "path",
                "/{it}",
                "label*",
                list(),
                r#"["",""]"#,
                "with an empty text or . as its one item or as two empty texts",
            ),
            (
                "path",
                "/x/.{it}",
                "simple",
                text(),
                r#"".""#,
                "as an empty text or as .",
            ),
            (
                "path",
                "/{it}",
                "label",
                text(),
                r#""""#,
                "as an empty text or as .",
            ),
            (
                "path",
                "/{it}",
                "label",
                text(),
                r#"".""#,
                "as an empty text or as .",
            ),
            (
                "path",
                "/{it}",
                "label",
                list(),
                r#"["."]"#,
                "with an empty text or . as",
            ),
        ] {
            let mut one = required(parameter("it", at, schema.clone()));
            one["style"] = style.trim_end_matches('*').into();
            one["explode"] = style.ends_with('*').into();
            let map = json!({(at):{"it":"it"}});
            let mut raw = bound(edition, "get", path, plain(json!([one])), map);
            raw["operations"]["use"]["input"] = object(json!({"it":schema}), &["it"]);
            let mounts = mount(&raw, picked());
            assert!(
                noted(&mounts, &["it ", note]),
                "{note}: {:?}",
                mounts.notes()
            );
            let given = format!(r#"{{"it":{given}}}"#);
            let got = travels(&raw, picked(), Some(&given)).await;
            assert!(got.is_err(), "{at} {path} {style} {given}: {got:?}");
        }
    }
}

/// In 3.1 no caller can elect an alternative with a name that is no scheme (OA31-023).
#[test]
fn an_alternative_with_an_unknown_scheme_is_noted() {
    let target = plain(json!([parameter("tag", "query", text())]));
    let map = json!({"query":{"tag":"tag"}});
    let mut raw = bound(EDITIONS[0], "get", "/a", target, map);
    raw["operations"]["use"]["input"] = object(json!({"tag":text()}), &["tag"]);
    api(&mut raw)["security"] = json!([{}, {"gone":[]}]);
    let mounts = mount(&raw, picked());
    assert!(
        noted(&mounts, &["no caller can use", "gone"]),
        "{:?}",
        mounts.notes()
    );
}
