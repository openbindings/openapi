//! A schema means the same in the OpenAPI document as in the OBI, wherever it stands.
mod support;
use openbindings_openapi_exposure::{Edition, Place};
use serde_json::{Value, json};
use support::*;

const EDITIONS: [Edition; 2] = [Edition::V31, Edition::V32];

fn shop(schemas: Value, operations: Value) -> openbindings::ConformantDocument {
    conformant(&json!({
        "openbindings": "0.2.0", "name": "Shop", "schemas": schemas, "operations": operations,
    }))
}
fn content(of: &Value) -> &Value {
    &of["content"]["application/json"]["schema"]
}
fn nothing_left_out(notes: &[String]) {
    let left = notes
        .iter()
        .any(|note| note.contains("not in the OpenAPI document"));
    assert!(!left, "{notes:?}");
}
fn count(of: &Value, text: &str) -> usize {
    of.to_string().matches(text).count()
}

#[test]
fn an_absolute_reference_stays_as_it_is() {
    let far = json!({"$ref": "https://schemas.example/b#/$defs/x%20y", "description": "far"});
    let text = json!({"type": "string"});
    let input = object(json!({"id": text, "b": far}), &["id", "b"]);
    let document = document(json!({"one": {"input": input, "output": far}}));
    let places = vec![
        ("one", Place::at("PUT", "/one/{id}").body("b")),
        ("one", Place::at("POST", "/two/{id}")),
        ("one", Place::usual("one")),
    ];
    for edition in EDITIONS {
        let all = set(&document, places.clone()).unwrap();
        let made = all.describe_for(&address(), edition).unwrap();
        let paths = &made.openapi["paths"];
        let one = &paths["/one/{id}"]["put"];
        assert_eq!(*content(&one["requestBody"]), far);
        assert_eq!(*content(&one["responses"]["200"]), far);
        assert_eq!(
            content(&paths["/two/{id}"]["post"]["requestBody"])["properties"]["b"],
            far
        );
        assert_eq!(*content(&paths["/one"]["post"]["requestBody"]), input);
        nothing_left_out(&made.notes);
    }
}

/// A tree that refers to itself by its own `$id`, relative and absolute.
fn tree() -> Value {
    json!({
        "$id": "https://schemas.example/tree.json", "type": "object",
        "properties": {
            "next": {"$ref": "#"}, "leaf": {"$ref": "#/$defs/leaf"}, "other": {"$ref": "tree.json"}},
        "$defs": {"leaf": {"type": "string"}},
    })
}

#[test]
fn a_schema_with_an_id_is_written_once_and_unchanged() {
    let by_id = json!({"$ref": "https://schemas.example/tree.json"});
    let by_place = json!({"$ref": "#/schemas/Tree"});
    let document = shop(
        json!({"Tree": tree()}),
        json!({"one": {"input": by_id, "output": by_place}}),
    );
    let all = set(&document, vec![("one", Place::usual("one").outcome(409))]).unwrap();
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        let one = &made.openapi["paths"]["/one"]["post"];
        assert_eq!(*content(&one["requestBody"]), by_id);
        let moved = json!({"$ref": "#/components/schemas/Tree"});
        assert_eq!(*content(&one["responses"]["200"]), moved);
        assert_eq!(*content(&one["responses"]["409"]), moved);
        assert_eq!(
            made.openapi["components"]["schemas"],
            json!({"Tree": tree()})
        );
        nothing_left_out(&made.notes);
    }
}

/// Stated in the operation itself, it would be copied to each answer.
#[tokio::test]
async fn an_id_inside_an_operation_is_written_once_too() {
    let document = document(json!({"one": {
        "input": object(json!({"id": {"type": "string"}, "tree": tree()}), &["id"]),
        "output": tree().as_object().map(|tree| {
            let mut other = tree.clone();
            other.insert("$id".into(), "https://schemas.example/other/tree.json".into());
            other
        }),
    }}));
    let place = Place::at("PUT", "/one/{id}").outcome(409);
    let all = set(&document, vec![("one", place)]).unwrap();
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        let one = &made.openapi["paths"]["/one/{id}"]["put"];
        let output = json!({"$ref": "#/components/schemas/operations_2Fone_2Foutput"});
        assert_eq!(*content(&one["responses"]["200"]), output);
        assert_eq!(*content(&one["responses"]["409"]), output);
        assert_eq!(
            content(&one["requestBody"])["properties"]["tree"],
            json!({"$ref": "#/components/schemas/operations_2Fone_2Finput/properties/tree"})
        );
        assert_eq!(
            count(
                &made.openapi,
                r#""$id":"https://schemas.example/tree.json""#
            ),
            1
        );
        assert_eq!(
            count(
                &made.openapi,
                r#""$id":"https://schemas.example/other/tree.json""#
            ),
            1
        );
        let copy = &made.openapi["components"]["schemas"]["operations_2Fone_2Finput"];
        assert_eq!(copy["properties"]["tree"], tree());
    }
    let sent = r#"{"id":"7","tree":{"leaf":"x"}}"#;
    assert_eq!(
        travels(&all, "one", Some(sent)).await,
        Ok(Some(sent.into()))
    );
}

/// OpenBindings reads `#` from the document, so an operation's own definitions are named so.
#[test]
fn a_reference_into_an_operation_gets_a_component() {
    let input = json!({
        "type": "object", "required": ["id"],
        "properties": {"id": {"type": "string"}, "b": {"$ref": "#/operations/one/input/$defs/B"}},
        "$defs": {"B": {"type": "array", "items": {"$ref": "#/operations/one/input/$defs/B"}}},
    });
    let document = document(json!({"one": {"input": input}}));
    let all = set(&document, vec![("one", Place::at("PUT", "/one/{id}"))]).unwrap();
    let made = all.describe(&address()).unwrap();
    let body = content(&made.openapi["paths"]["/one/{id}"]["put"]["requestBody"]);
    let target = "#/components/schemas/operations_2Fone_2Finput/$defs/B";
    assert_eq!(body["properties"]["b"], json!({"$ref": target}));
    let found = made.openapi.pointer(&target[1..]).unwrap();
    assert_eq!(*found, json!({"type": "array", "items": {"$ref": target}}));
    nothing_left_out(&made.notes);
}

#[test]
fn a_forbidden_name_becomes_one_that_can_be_read_back() {
    let order = |name: &str| json!({"$ref": format!("#/schemas/{name}")});
    let schemas = json!({
        "acme/my_order": {"type": "object", "properties": {"next": order("acme~1my_order")}},
        "plain_name": {"type": "string"}, "é": {"type": "string"},
    });
    let document = shop(
        schemas.clone(),
        json!({"one": {"output": order("acme~1my_order")}, "two": {"output": order("plain_name")},
            "three": {"output": order("%C3%A9")}}),
    );
    let names = ["one", "two", "three"];
    let all = set(&document, names.map(|it| (it, Place::usual(it))).into()).unwrap();
    for edition in EDITIONS {
        let made = all.describe_for(&address(), edition).unwrap();
        let components = made.openapi["components"]["schemas"].as_object().unwrap();
        let names: Vec<_> = components.keys().collect();
        assert_eq!(names, ["_C3_A9", "acme_2Fmy_5Forder", "plain_name"]);
        let target = json!({"$ref": "#/components/schemas/acme_2Fmy_5Forder"});
        let one = &made.openapi["paths"]["/one"]["post"]["responses"]["200"];
        assert_eq!(*content(one), target);
        assert_eq!(
            components["acme_2Fmy_5Forder"]["properties"]["next"],
            target
        );
        let said = "the schema acme/my_order has the name acme_2Fmy_5Forder";
        assert!(
            made.notes.iter().any(|note| note.starts_with(said)),
            "{:?}",
            made.notes
        );
        // The OBI keeps its own names.
        let public: Value = serde_json::from_str(&made.document.value().text()).unwrap();
        assert_eq!(public["schemas"], schemas);
    }
}

#[test]
fn two_schemas_never_share_one_new_name() {
    let document = shop(
        json!({"acme/Order": {"type": "object"}, "acme_2FOrder": {"type": "string"}}),
        json!({"one": {"output": {"$ref": "#/schemas/acme~1Order"}},
            "two": {"output": {"$ref": "#/schemas/acme_2FOrder"}}}),
    );
    let both = vec![("one", Place::usual("one")), ("two", Place::usual("two"))];
    for edition in EDITIONS {
        let all = set(&document, both.clone()).unwrap();
        let why = reasons(all.describe_for(&address(), edition));
        assert!(why.contains("/schemas/acme_2FOrder") && why.contains("/schemas/acme~1Order"));
        assert!(
            why.ends_with("Rename one of them (a limit of OpenAPI)"),
            "{why}"
        );
        // Only one of them is in the description.
        let one = set(&document, both[..1].to_vec()).unwrap();
        assert!(one.describe_for(&address(), edition).is_ok());
    }
}

fn failing(response: Value) -> Place {
    Place::usual("one").fails("409", response)
}
fn problems() -> openbindings::ConformantDocument {
    shop(
        json!({"Problem": {"type": "object", "properties": {"of": {"$ref": "#/schemas/acme~1Part"}}},
            "acme/Part": {"type": "string"}, "Unused": {"type": "null"}}),
        json!({"one": {"input": false, "output": {"type": "string"}}}),
    )
}

#[test]
fn a_failure_brings_the_schemas_that_it_uses() {
    let response = |problem: &str, part: &str| {
        json!({
            "description": "Taken",
            "headers": {"Why": {"schema": {"$ref": part}}},
            "content": {"application/problem+json": {
                "schema": {"allOf": [{"$ref": problem}, {"$ref": "https://schemas.example/p"}]},
                "example": {"$ref": "#/just/data"}}},
        })
    };
    let published = response(
        "#/components/schemas/Problem",
        "#/components/schemas/acme_2FPart",
    );
    for (problem, part) in [
        ("#/schemas/Problem", "#/schemas/acme~1Part"),
        (
            "#/components/schemas/Problem",
            "#/components/schemas/acme_2FPart",
        ),
    ] {
        let all = set(&problems(), vec![("one", failing(response(problem, part)))]).unwrap();
        for edition in EDITIONS {
            let made = all.describe_for(&address(), edition).unwrap();
            let answer = &made.openapi["paths"]["/one"]["post"]["responses"]["409"];
            assert_eq!(*answer, published);
            assert_eq!(
                made.openapi["components"]["schemas"],
                json!({"acme_2FPart": {"type": "string"},
                    "Problem": {"type": "object", "properties": {
                        "of": {"$ref": "#/components/schemas/acme_2FPart"}}}})
            );
            // The OBI for callers has the operation's own schemas only.
            assert!(!made.document.value().text().contains("Failure"));
            assert!(made.document.value().get("schemas").is_none());
        }
    }
}

#[test]
fn a_failure_that_leads_nowhere_is_refused() {
    let with = |schema: Value| json!({"description": "x", "content": {"application/json": {"schema": schema}}});
    let to = |target: &str| json!({"$ref": target});
    for (response, words) in [
        (
            with(to("#/schemas/Nope")),
            "uses #/schemas/Nope, which leads to no schema",
        ),
        (
            with(to("#/components/schemas/Nope")),
            "uses #/components/schemas/Nope, which",
        ),
        (
            with(to("#/schemas/Problem/title")),
            "uses #/schemas/Problem/title, which",
        ),
        (
            with(json!({"items": to("common.json#/x")})),
            "uses common.json#/x, which",
        ),
        (with(to("#Problem")), "uses #Problem, which"),
        (
            to("#/components/responses/Taken"),
            "uses #/components/responses/Taken, which leads to nothing",
        ),
        (
            json!({"description": "x", "headers": {"A": to("#/components/headers/A")}}),
            "uses #/components/headers/A",
        ),
        (json!("SECRET"), "has a Response that is no object"),
    ] {
        let all = set(&problems(), vec![("one", failing(response))]).unwrap();
        for edition in EDITIONS {
            let why = reasons(all.describe_for(&address(), edition));
            assert!(why.starts_with("one: the failure 409 "), "{why}");
            assert!(
                why.contains(words) && !why.contains("SECRET"),
                "wanted {words}, got {why}"
            );
            assert!(why.ends_with("(to be settled in the mapping)"), "{why}");
        }
    }
}

#[test]
fn an_id_in_a_failure_names_one_schema() {
    let with = |schema: Value| json!({"description": "x", "content": {"application/json": {"schema": schema}}});
    let own = shop(
        json!({"Tree": tree()}),
        json!({"one": {"output": {"$ref": "#/schemas/Tree"}}}),
    );
    let twice = |document, one: Value, two: Value| {
        let place = Place::usual("one")
            .fails("409", with(one))
            .fails("410", with(two));
        set(document, vec![("one", place)])
            .unwrap()
            .describe(&address())
    };
    let why = reasons(twice(&own, tree(), json!({})));
    assert!(
        why.contains("the $id https://schemas.example/tree.json, and so has"),
        "{why}"
    );
    // The same schema at two failures is one schema.
    let plain = problems();
    let made = twice(&plain, tree(), tree()).unwrap();
    assert_eq!(count(&made.openapi, r#""$id""#), 1);
    let answers = &made.openapi["paths"]["/one"]["post"]["responses"];
    assert_eq!(answers["409"], answers["410"]);
    let target = content(&answers["409"])["$ref"].as_str().unwrap();
    assert_eq!(*made.openapi.pointer(&target[1..]).unwrap(), tree());
    let mut other = tree();
    other["title"] = "another".into();
    assert!(twice(&plain, tree(), other).is_err());
}

#[test]
fn fields_of_3_2_are_refused_for_3_1() {
    let media = |media: Value| json!({"description": "x", "content": {"application/json": media}});
    for (response, field) in [
        (
            json!({"summary": "x", "description": "x"}),
            "summary in a Response",
        ),
        (media(json!({"itemSchema": {}})), "itemSchema in a Media"),
        (
            media(json!({"$ref": "https://example.com/media"})),
            "$ref in a Media",
        ),
        (
            media(json!({"examples": {"a": {"dataValue": 1}}})),
            "dataValue in a Example",
        ),
        (
            json!({"description": "x", "links": {"a": {"operationId": "one", "server": {"url": "/", "name": "x"}}}}),
            "name in a Server",
        ),
    ] {
        let all = set(&problems(), vec![("one", failing(response))]).unwrap();
        let why = reasons(all.describe_for(&address(), Edition::V31));
        assert!(
            why.contains(field) && why.contains("only OpenAPI 3.2"),
            "{field}: {why}"
        );
        assert!(
            all.describe_for(&address(), Edition::V32).is_ok(),
            "{field}"
        );
    }
    let bare = set(&problems(), vec![("one", failing(json!({"summary": "x"})))]).unwrap();
    assert!(bare.describe_for(&address(), Edition::V32).is_ok());
    let bare = set(&problems(), vec![("one", failing(json!({})))]).unwrap();
    let why = reasons(bare.describe_for(&address(), Edition::V31));
    assert!(
        why.contains("has no description, which OpenAPI 3.1 requires"),
        "{why}"
    );
}

/// A component name can stand for two schemas, and only one of them is meant.
#[test]
fn a_failure_that_could_mean_two_schemas_is_refused() {
    let text = |most: u64| json!({"type": "string", "maxLength": most});
    let document = shop(
        json!({"a/b": text(1), "a_2Fb": text(2)}),
        json!({"one": {"input": false}}),
    );
    let to = |target: &str| {
        let schema = json!({"$ref": target});
        let content = json!({"application/json": {"schema": schema}});
        failing(json!({"description": "Conflict", "content": content}))
    };
    for edition in EDITIONS {
        let made = |target: &str| {
            let all = set(&document, vec![("one", to(target))]).unwrap();
            all.describe_for(&address(), edition)
        };
        let why = reasons(made("#/components/schemas/a_2Fb"));
        let said = "one: the failure 409 uses #/components/schemas/a_2Fb, and several schemas have that name";
        assert!(why.starts_with(said) && why.lines().count() == 1, "{why}");
        for (target, most) in [("#/schemas/a~1b", 1), ("#/schemas/a_2Fb", 2)] {
            let api = made(target).unwrap().openapi;
            assert_eq!(api["components"]["schemas"]["a_2Fb"], text(most));
        }
    }
}
