//! Generation without adaptation, adaptation without generation, and the comparison of
//! addresses before and after a change.
mod support;
use openbindings_openapi_exposure::{Address, Place, Target, reassigned};
use serde_json::json;
use support::*;

/// An application with routes of its own states its own refusals, and none of this package.
#[test]
fn generation_alone_declares_only_what_the_application_says() {
    let input = object(json!({"id": {"type": "string"}}), &["id"]);
    let document = document(json!({"getOrder": {"input": input}}));
    let place =
        Place::at("GET", "/orders/{id}").fails("404", json!({"description": "No such order"}));
    let all = set(&document, vec![("getOrder", place)]).unwrap();
    let described = all
        .describe(&Address {
            own_reading: true,
            ..address()
        })
        .unwrap();
    let responses = &described.openapi["paths"]["/orders/{id}"]["get"]["responses"];
    assert_eq!(
        responses.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["200", "204", "404"]
    );
    assert_eq!(responses["404"]["description"], "No such order");
}

/// The description is somebody else's and stays as it is. The host states by hand what its
/// binding says, and nothing is generated.
#[tokio::test]
async fn adaptation_alone_serves_a_binding_that_was_there() {
    let openapi = json!({"openapi": "3.1.0", "info": {"title": "x", "version": "1"}, "servers": [{"url": "https://shop.example/shop"}],
        "paths": {"/orders/{order-id}": {"post": {
            "parameters": [
                {"name": "order-id", "in": "path", "required": true, "schema": {"type": "string"}},
                {"name": "tag", "in": "query", "schema": {"type": "array", "items": {"type": "string"}}}],
            "requestBody": {"content": {"application/json": {}}},
            "responses": {"201": {"description": "x", "content": {"application/json": {}}}, "202": {"description": "x"}, "4XX": {"description": "x"}}}}}});
    let input = object(
        json!({"id": {"type": "string"}, "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1}, "note": {}}),
        &["id"],
    );
    let document = conformant(&json!({"openbindings": "0.2.0",
        "operations": {"change": {"input": input}},
        "sources": {"api": {"kind": "local.openapi-3.1.r3", "data": {"document": openapi}}},
        "bindings": {"b": {"operation": "change", "source": "api", "data": {"path": "/orders/{order-id}", "method": "post",
            "input": {"path": {"order-id": "id"}, "query": {"tag": "tags"}, "body": "note"}}}}}));
    // The name of a path's field is not sent, so it can be the member's.
    let place = Place::at("POST", "/orders/{id}")
        .query("tag", "tags")
        .body("note")
        .success(201)
        .empty(202);
    let all = set(&document, vec![("change", place)]).unwrap();
    for (gives, values) in [
        (Gives::One(Some(json!([1]))), vec!["[1]".to_owned()]),
        (Gives::One(None), vec![]),
    ] {
        let host = Host::new(&all, gives);
        let input = r#"{"id":"7","note":[null],"tags":["a","b"]}"#;
        let seen = call_with(&host, &document, "b", Some(input), None).await;
        assert_eq!(
            seen,
            Seen {
                values,
                error: None
            }
        );
        assert_eq!(
            host.reached.lock().unwrap()[0].1.as_ref().unwrap().text(),
            input
        );
    }
}

#[test]
fn every_address_that_means_something_else_is_named() {
    let at = |method: &str, path: &str, (owner, operation): (&str, &str)| Target {
        method: method.into(),
        path: path.into(),
        owner: owner.into(),
        operation: operation.into(),
        except: vec![],
        reserved: vec![],
    };
    let named = |earlier: &[Target], later: &[Target]| {
        reassigned(earlier, later, |a, b| {
            (&a.owner, &a.operation) == (&b.owner, &b.operation)
        })
        .iter()
        .map(|it| {
            let name = |it: &Target| format!("{}#{}", it.owner, it.operation);
            format!("{} {}", name(&it.was), name(&it.now))
        })
        .collect::<Vec<_>>()
    };
    let (task, all) = (
        at("GET", "/tasks/{id}", ("a", "task")),
        at("GET", "/tasks/all", ("a", "all")),
    );
    let both = [task.clone(), all.clone()];
    assert_eq!(named(&both, &both), [""; 0]);
    assert_eq!(
        named(&both[..1], &both),
        ["a#task a#all"],
        "a fixed path takes a value from an old template"
    );
    assert_eq!(
        named(&both, &both[..1]),
        ["a#all a#task"],
        "a removed address falls through to a template"
    );
    assert_eq!(
        named(&both[1..], &[at("GET", "/tasks/all", ("b", "all"))]),
        ["a#all b#all"],
        "another application"
    );
    assert_eq!(
        named(&both[1..], &[at("GET", "/tasks/{other}", ("a", "all"))]),
        [""; 0],
        "the same operation"
    );
    assert_eq!(
        named(&both[1..], &[at("PUT", "/tasks/all", ("b", "all"))]),
        [""; 0]
    );
    let (tasks, new) = (
        at("GET", "/tasks/{x}", ("a", "other")),
        at("GET", "/tasks/{x}", ("a", "task")),
    );
    assert_eq!(
        named(&both[1..], &both),
        [""; 0],
        "a template around a fixed path that stays"
    );
    assert_eq!(named(&[], &both), [""; 0]);
    assert_eq!(
        named(&both, &both[1..]),
        [""; 0],
        "callers of the old template knew the fixed path"
    );
    assert_eq!(
        named(&both[..1], &[tasks, all.clone()]),
        ["a#task a#other", "a#task a#all"]
    );
    assert_eq!(
        named(&both, &[new, all.clone()]),
        [""; 0],
        "only the field has another name"
    );
    assert!(
        reassigned(
            &both[1..],
            &[at("GET", "/tasks/all", ("b", "all"))],
            |_, _| true
        )
        .is_empty(),
        "the host says so"
    );
    let kept = Target {
        except: vec![("id".into(), "all".into())],
        ..task.clone()
    };
    assert_eq!(
        named(&both[1..], &[kept]),
        [""; 0],
        "the new one refuses it"
    );
    // Removed in one version, used again two later: only the first set shows it.
    let (first, second, third) = ([all.clone()], [], [at("GET", "/tasks/all", ("a", "new"))]);
    assert_eq!(named(&first, &second), [""; 0]);
    assert_eq!(named(&second, &third), [""; 0]);
    assert_eq!(
        named(&[&first[..], &second].concat(), &third),
        ["a#all a#new"]
    );
    let document =
        document(json!({"task": {"input": object(json!({"id": {"type": "string"}}), &["id"])}}));
    let set = set(
        &document,
        vec![("task", Place::at("GET", "/{id}").except("id", &["x"]))],
    )
    .unwrap();
    let except = vec![("id".to_owned(), "x".to_owned())];
    assert_eq!(set.targets("/tasks", "a"), [Target { except, ..task }]);
    // The host knows a new name of its own operation, and the text of a change names both.
    let (old, new) = (
        at("GET", "/x", ("a", "all")),
        at("GET", "/{y}", ("b", "every")),
    );
    let renamed = |was: &Target, now: &Target| was.operation == "all" && now.operation == "every";
    let (old, new) = ([old], [new]);
    assert!(reassigned(&old, &new, renamed).is_empty());
    assert_eq!(
        reassigned(&old, &new, |_, _| false)[0].to_string(),
        "GET /x was all of a, and requests for it can now reach every of b at /{y}"
    );
}
