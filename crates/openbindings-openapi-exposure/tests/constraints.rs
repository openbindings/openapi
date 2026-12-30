//! What an input says of several members stands in the description where a part of the request
//! can say it. What no part can say needs the author's word. An evaluator of its own compares
//! the operation's input with the described parts, value by value.
mod support;
use openbindings::JsonLimits;
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{Edition, Loss, Mount, Mounts, Place};
use serde_json::{Map, Value, json};
use support::*;

/// JSON Schema for the keywords used here, written without a look at the crate.
fn valid(root: &Value, schema: &Value, value: &Value) -> bool {
    evaluated(root, schema, value).is_some()
}
/// The members that a schema looked at, if the value meets it.
fn evaluated(root: &Value, schema: &Value, value: &Value) -> Option<Vec<String>> {
    let Value::Object(schema) = schema else {
        return (*schema == true).then(Vec::new);
    };
    let kind = match value {
        Value::String(_) => "string",
        Value::Object(_) => "object",
        Value::Number(_) => "integer",
        _ => "other",
    };
    let names = |of: &Value| -> Vec<String> {
        let all = of.as_array().unwrap();
        all.iter().map(|it| it.as_str().unwrap().into()).collect()
    };
    let empty = Map::new();
    let object = value.as_object();
    let own = object.unwrap_or(&empty);
    let has = |name: &String| own.contains_key(name);
    let size = own.len() as u64;
    let matches = |pattern: &str, name: &str| match pattern {
        "^i" => name.starts_with('i'),
        "^x" => name.starts_with('x'),
        "^[a-z]+$" => name.bytes().all(|it| it.is_ascii_lowercase()),
        other => panic!("{other}"),
    };
    let fine = |schema: &Value, value: &Value| valid(root, schema, value);
    let (mut seen, mut beside) = (Vec::<String>::new(), Vec::<String>::new());
    let near = |it: Option<Vec<String>>, beside: &mut Vec<String>| {
        let met = it.is_some();
        beside.extend(it.unwrap_or_default());
        met
    };
    for (name, rule) in schema {
        let met =
            match &**name {
                "type" => rule == kind,
                "maxLength" => value
                    .as_str()
                    .is_none_or(|it| it.len() as u64 <= rule.as_u64().unwrap()),
                "minLength" => value
                    .as_str()
                    .is_none_or(|it| it.len() as u64 >= rule.as_u64().unwrap()),
                "pattern" => value
                    .as_str()
                    .is_none_or(|it| matches(rule.as_str().unwrap(), it)),
                "const" => rule == value,
                "enum" => rule.as_array().unwrap().contains(value),
                "$ref" => {
                    let at = rule.as_str().unwrap().strip_prefix('#').unwrap();
                    near(
                        evaluated(root, root.pointer(at).unwrap(), value),
                        &mut beside,
                    )
                }
                "minProperties" => object.is_none() || size >= rule.as_u64().unwrap(),
                "maxProperties" => object.is_none() || size <= rule.as_u64().unwrap(),
                "required" => object.is_none() || names(rule).iter().all(has),
                "dependentRequired" => rule
                    .as_object()
                    .unwrap()
                    .iter()
                    .all(|(key, all)| !has(key) || names(all).iter().all(has)),
                "dependentSchemas" => rule.as_object().unwrap().iter().all(|(key, rule)| {
                    !has(key) || near(evaluated(root, rule, value), &mut beside)
                }),
                "properties" => rule.as_object().unwrap().iter().all(|(key, rule)| {
                    own.get(key).is_none_or(|it| {
                        seen.push(key.clone());
                        fine(rule, it)
                    })
                }),
                "patternProperties" => rule.as_object().unwrap().iter().all(|(pattern, rule)| {
                    own.iter()
                        .filter(|(key, _)| matches(pattern, key))
                        .all(|(key, it)| {
                            seen.push(key.clone());
                            fine(rule, it)
                        })
                }),
                "propertyNames" => own.keys().all(|key| fine(rule, &json!(key))),
                "allOf" => rule
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|it| near(evaluated(root, it, value), &mut beside)),
                "anyOf" | "oneOf" => {
                    let all = rule.as_array().unwrap().iter();
                    let met: Vec<_> = all.filter_map(|it| evaluated(root, it, value)).collect();
                    let good = if name == "anyOf" {
                        !met.is_empty()
                    } else {
                        met.len() == 1
                    };
                    beside.extend(met.into_iter().flatten());
                    good
                }
                "not" => !fine(rule, value),
                "if" => {
                    let met = near(evaluated(root, rule, value), &mut beside);
                    let next = schema.get(if met { "then" } else { "else" });
                    next.is_none_or(|it| near(evaluated(root, it, value), &mut beside))
                }
                "then"
                | "else"
                | "additionalProperties"
                | "unevaluatedProperties"
                | "title"
                | "description" => true,
                other => panic!("{other} is not read here"),
            };
        if !met {
            return None;
        }
    }
    for name in ["additionalProperties", "unevaluatedProperties"] {
        let Some(rule) = schema.get(name) else {
            continue;
        };
        if name == "unevaluatedProperties" {
            seen.append(&mut beside);
        }
        for (key, it) in own {
            if !seen.contains(key) {
                if !fine(rule, it) {
                    return None;
                }
                beside.push(key.clone());
            }
        }
    }
    seen.append(&mut beside);
    Some(seen)
}

/// Every object of these members, each left out or with one of two values.
fn inputs() -> Vec<Value> {
    let mut all = vec![json!({})];
    for name in ["id", "tag", "a", "b", "xa"] {
        let with = |value: &str| {
            let mut with = all.clone();
            for one in &mut with {
                one[name] = value.into();
            }
            with
        };
        let (short, long) = (with("s"), with("longer"));
        all.extend(short);
        all.extend(long);
    }
    all
}

/// Whether a caller who follows the OpenAPI document may send this input.
fn allowed(openapi: &Value, operation: &Value, input: &Value) -> bool {
    let mut left = input.as_object().unwrap().clone();
    for parameter in operation["parameters"].as_array().into_iter().flatten() {
        let given = left.remove(parameter["name"].as_str().unwrap());
        let fits = match &given {
            Some(value) => valid(openapi, &parameter["schema"], value),
            None => parameter["required"] != true,
        };
        if !fits {
            return false;
        }
    }
    let Some(body) = operation.get("requestBody") else {
        return left.is_empty();
    };
    if left.is_empty() && body["required"] == false {
        return true;
    }
    let schema = &body["content"]["application/json"]["schema"];
    valid(openapi, schema, &left.into())
}

const MEMBERS: [&str; 4] = ["id", "tag", "a", "b"];
fn input(more: Value) -> Value {
    let text = json!({"type": "string"});
    let mut input = json!({"type": "object", "required": ["id"], "properties": {}});
    for name in MEMBERS {
        input["properties"][name] = text.clone();
    }
    let all = input.as_object_mut().unwrap();
    all.extend(more.as_object().unwrap().clone());
    input
}
fn shared(input: &Value) -> Value {
    json!({
        "openbindings": "0.2.0", "name": "Shop",
        "schemas": {
            "Pair": {"dependentRequired": {"a": ["b"]}},
            "WithId": {"required": ["id", "a"]},
            "Again": {"anyOf": [{"$ref": "#/schemas/Again"}, {"required": ["a"]}]},
        },
        "operations": {"one": {"input": input}},
    })
}
fn put() -> Place {
    Place::at("PUT", "/x/{id}")
}
fn tagged() -> Place {
    put().query("tag", "tag")
}

/// Described without a loss, and then exactly as the operation says it.
#[track_caller]
fn exact(more: Value, place: Place) -> Vec<Value> {
    let input = input(more);
    let document = conformant(&shared(&input));
    let all = set(&document, vec![("one", place)]).unwrap_or_else(|why| panic!("{input}: {why:?}"));
    [Edition::V31, Edition::V32]
        .map(|edition| {
            let openapi = all.describe_for(&address(), edition).unwrap().openapi;
            let item = openapi["paths"]
                .as_object()
                .unwrap()
                .values()
                .next()
                .unwrap();
            let operation = item.as_object().unwrap().values().next().unwrap();
            for value in inputs() {
                assert_eq!(
                    allowed(&openapi, operation, &value),
                    valid(&shared(&input), &input, &value),
                    "{value} for {input}\nis described as {operation:#}"
                );
            }
            operation.clone()
        })
        .into()
}
/// Refused with these words until the author accepts it, and then no valid input is excluded.
/// OpenAPI is blamed only for what counts or names members of two parts.
#[track_caller]
fn across(more: Value, place: Place, words: &str) -> Value {
    let plain = ["maxProperties", "minProperties", "dependentRequired"];
    let certain = words.split(", ").all(|word| plain.contains(&word));
    lost(more, place, words, certain)
}
#[track_caller]
fn lost(more: Value, place: Place, words: &str, certain: bool) -> Value {
    let input = input(more);
    let document = conformant(&shared(&input));
    let why = reasons(set(&document, vec![("one", place.clone())]));
    let (who, limit) = match certain {
        true => ("no part of the request", "(a limit of OpenAPI)"),
        false => (
            "this package finds no part of the request that",
            "(a limit of this package)",
        ),
    };
    let said = format!("{who} can say the input's {words}, as");
    assert!(why.contains(&said), "wanted {said:?}, got {why}");
    assert!(why.contains("Accept Loss::Constraint"), "{why}");
    assert!(why.ends_with(limit), "{why}");
    let all = set(&document, vec![("one", place.accept(Loss::Constraint))]).unwrap();
    assert!(
        all.notes().iter().any(|it| it.contains(&said)),
        "{:?}",
        all.notes()
    );
    let openapi = all.describe(&address()).unwrap().openapi;
    let item = openapi["paths"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let operation = item.as_object().unwrap().values().next().unwrap();
    let mut wider = false;
    for value in inputs() {
        let (told, meant) = (
            allowed(&openapi, operation, &value),
            valid(&shared(&input), &input, &value),
        );
        assert!(
            told || !meant,
            "{value} for {input}\nis described as {operation:#}"
        );
        wider |= told && !meant;
    }
    assert!(wider, "nothing is lost for {input}: {operation:#}");
    operation.clone()
}
fn body(operation: &Value) -> &Value {
    &operation["requestBody"]["content"]["application/json"]["schema"]
}

#[test]
fn a_constraint_on_members_of_the_body_is_copied() {
    let pair = json!({"dependentRequired": {"a": ["b"]}});
    for operation in exact(pair.clone(), put()) {
        assert_eq!(body(&operation)["dependentRequired"], json!({"a": ["b"]}));
    }
    for more in [
        pair,
        json!({"maxProperties": 2}),
        json!({"minProperties": 3}),
        json!({"maxProperties": 2, "minProperties": 2}),
        json!({"allOf": [{"required": ["b"]}, {"$ref": "#/schemas/Pair"}]}),
        json!({"oneOf": [{"required": ["a"]}, {"required": ["b"]}]}),
        json!({"anyOf": [{"properties": {"a": {"const": "s"}}}, {"required": ["b"]}]}),
        json!({"not": {"required": ["a", "b"]}}),
        json!({"if": {"required": ["a"]}, "then": {"required": ["b"]}, "else": {"maxProperties": 1}}),
        json!({"dependentSchemas": {"a": {"properties": {"b": {"maxLength": 2}}}}}),
        json!({"patternProperties": {"^x": {"maxLength": 2}}, "additionalProperties": false}),
        json!({"propertyNames": {"maxLength": 2}}),
        json!({"additionalProperties": {"maxLength": 2}}),
        json!({"unevaluatedProperties": false}),
        // The inner `true` looks at every member, so nothing is left for the outer one.
        json!({"unevaluatedProperties": false, "allOf": [{"required": ["id", "a"], "unevaluatedProperties": true}]}),
        json!({"unevaluatedProperties": false, "anyOf": [{"required": ["id", "a"], "unevaluatedProperties": {}}, {"required": ["b"]}]}),
        json!({"unevaluatedProperties": {"maxLength": 2}, "anyOf": [{"required": ["a"]}, {"properties": {"xa": true}}]}),
    ] {
        exact(more, put());
    }
}

/// A member that every request has is known to be there, so the rest can be said of the body.
#[test]
fn a_member_that_is_always_there_is_taken_as_there() {
    for operation in exact(
        json!({"oneOf": [{"required": ["id", "a"]}, {"required": ["id", "b"]}]}),
        put(),
    ) {
        assert_eq!(
            body(&operation)["oneOf"],
            json!([{"required": ["a"]}, {"required": ["b"]}])
        );
    }
    for more in [
        json!({"dependentRequired": {"id": ["a"]}}),
        json!({"dependentRequired": {"a": ["id", "b"]}}),
        json!({"dependentSchemas": {"id": {"required": ["b"]}}}),
        json!({"allOf": [{"$ref": "#/schemas/WithId"}]}),
        json!({"anyOf": [{"$ref": "#/schemas/WithId"}, {"required": ["b"]}]}),
        json!({"anyOf": [{"required": ["id"]}, {"required": ["b"]}]}),
        json!({"not": {"minProperties": 3}}),
        json!({"oneOf": [
            {"required": ["a"], "properties": {"id": true, "a": true}, "additionalProperties": false},
            {"required": ["b"]}]}),
    ] {
        exact(more, put());
    }
    // `allOf` makes an optional member a required one, also outside the body.
    for operation in exact(json!({"allOf": [{"required": ["tag", "a"]}]}), tagged()) {
        assert_eq!(operation["parameters"][1]["required"], true);
        assert_eq!(operation["requestBody"]["required"], true);
    }
}

#[test]
fn what_is_said_of_one_member_stands_at_its_place() {
    for operation in exact(
        json!({"allOf": [{"properties": {"id": {"maxLength": 2}, "a": {"maxLength": 2}}}]}),
        put(),
    ) {
        assert_eq!(
            operation["parameters"][0]["schema"],
            json!({"type": "string", "allOf": [{"type": "string"}, {"maxLength": 2}]})
        );
    }
    for more in [
        json!({"patternProperties": {"^i": {"maxLength": 2}}}),
        json!({"allOf": [{"properties": {"a": true}, "additionalProperties": {"maxLength": 2}}]}),
        json!({"propertyNames": {"enum": ["id", "a"]}}),
        json!({"allOf": [{"patternProperties": {"^i": {"maxLength": 2}}}, {"$ref": "#/schemas/Pair"}]}),
    ] {
        exact(more.clone(), put());
        exact(more, tagged());
    }
    // One member as the whole body is a place of its own too.
    let input = object(
        json!({"id": {"type": "string"}, "a": {"type": "string"}}),
        &["id", "a"],
    );
    let mut input = input;
    input["allOf"] = json!([{"properties": {"a": {"maxLength": 2}}}]);
    let document = document(json!({"one": {"input": input}}));
    let all = set(&document, vec![("one", put().body("a"))]).unwrap();
    let openapi = all.describe(&address()).unwrap().openapi;
    let schema = body(&openapi["paths"]["/x/{id}"]["put"]);
    assert_eq!(
        schema["allOf"],
        json!([{"type": "string"}, {"maxLength": 2}])
    );
}

#[test]
fn a_constraint_across_places_needs_the_authors_word() {
    // The branches speak of a value in the path and of members in the body.
    let mixed = json!({"oneOf": [
        {"properties": {"id": {"const": "s"}}, "required": ["a"]},
        {"properties": {"id": {"const": "longer"}}, "required": ["b"]}]});
    let operation = across(mixed, put(), "oneOf");
    assert!(body(&operation).get("oneOf").is_none());
    // A closed branch counts the member in the path, which it does not name.
    let closed = json!({"anyOf": [
        {"properties": {"a": true}, "additionalProperties": false}, {"required": ["b"]}]});
    across(closed, put(), "anyOf");
    for (more, words) in [
        (json!({"maxProperties": 2}), "maxProperties"),
        (json!({"minProperties": 3}), "minProperties"),
        (
            json!({"dependentRequired": {"tag": ["a"]}}),
            "dependentRequired",
        ),
        (
            json!({"dependentRequired": {"a": ["tag", "b"]}}),
            "dependentRequired",
        ),
        (
            json!({"dependentSchemas": {"tag": {"required": ["b"]}}}),
            "dependentSchemas",
        ),
        (json!({"not": {"required": ["tag", "a"]}}), "not"),
        (
            json!({"if": {"required": ["tag"]}, "then": {"required": ["a"]}}),
            "if",
        ),
        (
            json!({"enum": [{"id": "s"}, {"id": "s", "a": "s"}]}),
            "enum",
        ),
        (
            json!({"allOf": [{"anyOf": [{"required": ["tag"]}, {"required": ["a"]}]}]}),
            "anyOf",
        ),
        (
            json!({"unevaluatedProperties": false, "oneOf": [{"required": ["tag"]}, {"properties": {"xa": true}}]}),
            "oneOf, unevaluatedProperties",
        ),
    ] {
        across(more, tagged(), words);
    }
    // What can be said is still said beside what cannot.
    let both = json!({"dependentRequired": {"tag": ["a"], "a": ["b"]}, "maxProperties": 3});
    let operation = across(both, tagged(), "dependentRequired, maxProperties");
    assert_eq!(body(&operation)["dependentRequired"], json!({"a": ["b"]}));
    assert_eq!(body(&operation)["maxProperties"], 2);
}

/// The names of members are fixed, but not every expression is read here.
#[test]
fn a_name_that_cannot_be_judged_is_not_guessed_at() {
    let input = input(json!({"propertyNames": {"pattern": "^[a-z]+$"}}));
    let document = conformant(&shared(&input));
    let why = reasons(set(&document, vec![("one", put())]));
    assert!(why.contains("the input's propertyNames"), "{why}");
    let input = self::input(json!({"patternProperties": {"^[a-z]+$": {"maxLength": 2}}}));
    let document = conformant(&shared(&input));
    let why = reasons(set(&document, vec![("one", put())]));
    assert!(why.contains("the input's patternProperties"), "{why}");
}

/// Without a body each member has a place of its own.
#[test]
fn members_in_the_query_alone_are_held_to_the_same_rule() {
    let get = || Place::at("GET", "/x/{id}");
    let closed = |more: Value| {
        let mut more = more;
        more["additionalProperties"] = false.into();
        more
    };
    exact(closed(json!({"dependentRequired": {"a": ["id"]}})), get());
    exact(closed(json!({"maxProperties": 4})), get());
    exact(
        closed(json!({"anyOf": [{"required": ["id"]}, {"required": ["b"]}]})),
        get(),
    );
    exact(closed(json!({"allOf": [{"required": ["b"]}]})), get());
    for (more, words) in [
        (json!({"maxProperties": 2}), "maxProperties"),
        (
            json!({"dependentRequired": {"a": ["b"]}}),
            "dependentRequired",
        ),
        (
            json!({"oneOf": [{"required": ["a"]}, {"required": ["b"]}]}),
            "oneOf",
        ),
    ] {
        // One object could describe all three, which this package does not do.
        lost(closed(more), get(), words, false);
    }
}

/// The limit is OpenAPI's only if no description could say it.
#[test]
fn the_limit_of_this_package_is_not_said_to_be_that_of_openapi() {
    let pair = || {
        let mut pair = json!({"dependentRequired": {"tag": ["a"]}});
        pair["additionalProperties"] = false.into();
        pair
    };
    let get = || Place::at("GET", "/x/{id}");
    lost(
        pair(),
        get().header("tag", "tag"),
        "dependentRequired",
        true,
    );
    lost(
        pair(),
        get().cookie("tag", "tag"),
        "dependentRequired",
        true,
    );
    let cookies = get().cookie("tag", "tag").cookie("a", "a");
    lost(pair(), cookies, "dependentRequired", false);
    // An open schema, and yet these four members are all that can come. So each is required.
    let document = conformant(&shared(&input(json!({"minProperties": 4}))));
    let why = reasons(set(&document, vec![("one", get().header("tag", "tag"))]));
    let said = "this package finds no part of the request that can say the input's minProperties";
    assert!(why.contains(said), "{why}");
}

/// With no required member a call without input stays possible, so the body is optional.
#[test]
fn a_body_that_only_other_members_call_for_is_named() {
    let mut input = input(json!({"anyOf": [{"required": ["a"]}, {"required": ["b"]}]}));
    input.as_object_mut().unwrap().remove("required");
    let document = conformant(&shared(&input));
    let place = Place::at("PUT", "/x").query("tag", "tag");
    let why = reasons(set(&document, vec![("one", place.clone())]));
    assert!(
        why.contains("need for a body beside other members"),
        "{why}"
    );
    let all = set(&document, vec![("one", place.accept(Loss::Constraint))]).unwrap();
    let openapi = all.describe(&address()).unwrap().openapi;
    let operation = &openapi["paths"]["/x"]["put"];
    assert_eq!(operation["requestBody"]["required"], false);
    assert_eq!(body(operation)["anyOf"], input["anyOf"]);
}

/// A schema that uses itself, and one whose references double at each step.
#[test]
fn references_do_not_multiply_the_work() {
    let input = input(json!({"allOf": [{"$ref": "#/schemas/Again"}]}));
    let document = conformant(&shared(&input));
    let why = reasons(set(&document, vec![("one", put())]));
    assert!(why.contains("the input's anyOf"), "{why}");

    let mut wide = shared(&self::input(json!({"allOf": [{"$ref": "#/schemas/S0"}]})));
    for n in 0..60 {
        let next = json!({"$ref": format!("#/schemas/S{}", n + 1)});
        wide["schemas"][format!("S{n}")] = json!({"anyOf": [{"allOf": [next]}, {"not": next}]});
    }
    wide["schemas"]["S60"] = json!({"required": ["tag", "a"]});
    let start = std::time::Instant::now();
    let why = reasons(set(&conformant(&wide), vec![("one", tagged())]));
    assert!(why.contains("Accept Loss::Constraint"), "{why}");
    assert!(start.elapsed().as_secs() < 20);
}

/// The reading follows the description: a body that must be there is asked for.
#[tokio::test]
async fn a_required_body_is_asked_for_and_the_input_arrives() {
    let input = input(json!({"allOf": [{"required": ["a"]}], "maxProperties": 2}));
    let document = conformant(&shared(&input));
    let all = set(&document, vec![("one", put())]).unwrap();
    let one = all.get("one").unwrap();
    let request = get(http::Method::PUT, "/x/7");
    let why = one.decode(&request, "/x/7", b"", JsonLimits::default());
    assert_eq!(why.unwrap_err().message, "the body is missing");
    let sent = r#"{"a":"s","id":"7"}"#;
    assert_eq!(
        travels(&all, "one", Some(sent)).await,
        Ok(Some(sent.into()))
    );
    // A parameter whose schema grew is written as before.
    let input = self::input(
        json!({"allOf": [{"properties": {"id": {"maxLength": 9}, "tag": {"minLength": 1}}}]}),
    );
    let all = set(&conformant(&shared(&input)), vec![("one", tagged())]).unwrap();
    let sent = r#"{"a":"s","id":"7","tag":"a b"}"#;
    assert_eq!(
        travels(&all, "one", Some(sent)).await,
        Ok(Some(sent.into()))
    );
}

/// Every reference is one more schema to look into, and the stack is no place to run out of.
#[test]
fn a_long_chain_of_references_ends_early() {
    let mut long = shared(&input(json!({"allOf": [{"$ref": "#/schemas/S0"}]})));
    for n in 0..5000 {
        long["schemas"][format!("S{n}")] = json!({"$ref": format!("#/schemas/S{}", n + 1)});
    }
    long["schemas"]["S5000"] = json!({"required": ["a"]});
    let document = conformant(&long);
    let small = std::thread::Builder::new().stack_size(1 << 20);
    let read = move || {
        // One has the whole input as its body, and the other a member beside the body.
        assert!(set(&document, vec![("one", Place::usual("one"))]).is_ok());
        reasons(set(&document, vec![("one", put())]))
    };
    let why = small.spawn(read).unwrap().join().unwrap();
    let said = "this package finds no part of the request that can say the input's $ref, as";
    assert!(why.contains(said), "{why}");
}

/// The notes of an existing binding whose operation has this input, on what its request does
/// not say. `body` is the schema and the media type of the source's body, and whether it is required.
fn unsaid(
    (kind, version): (&str, &str),
    input: &Value,
    map: Option<Value>,
    body: Option<(&Value, &str, bool)>,
) -> Vec<String> {
    let text = json!({"type": "string"});
    let parameter = |name: &str| json!({"name": name, "in": "query", "schema": text});
    let mut target = json!({"responses": {"204": {"description": "Done"}}});
    match body {
        None => target["parameters"] = json!([parameter("a"), parameter("b")]),
        Some((schema, media, required)) => {
            target["parameters"] = json!([parameter("tag")]);
            target["requestBody"] =
                json!({"required": required, "content": {media: {"schema": schema}}});
        }
    }
    let mut data = json!({"path": "/x", "method": "post"});
    if let Some(map) = map {
        data["input"] = map;
    }
    let document = conformant(&json!({
        "openbindings": "0.2.0",
        "operations": {"one": {"input": input}},
        "sources": {"api": {"kind": kind, "data": {"document": {
            "openapi": version, "info": {"title": "Shop", "version": "1"},
            "servers": [{"url": "https://shop.example/shop"}],
            "paths": {"/x": {"post": target}}}}}},
        "bindings": {"it": {"operation": "one", "source": "api", "data": data}},
    }));
    let it = Mount::binding("it").accept(Loss::NoInput);
    let it = it.accept(Loss::Parameters).accept(Loss::Blank);
    let mounts = Mounts::new(&document, [it]).unwrap_or_else(|why| panic!("{why:?}"));
    let notes = mounts.notes().iter();
    let notes = notes.filter(|it| it.contains("the request does not say"));
    notes.cloned().collect()
}
fn unsaid_note(what: &str) -> [String; 1] {
    [format!(
        "one: the request does not say the input's {what}. The host's check of the input decides"
    )]
}
/// A mount publishes nothing and loses no value, so what its request does not say is only
/// named, for a map of the members and for the native request alike.
#[test]
fn an_existing_binding_names_what_its_request_does_not_say() {
    let text = json!({"type": "string"});
    let with = |more: Value| {
        let mut input = object(json!({"a": text, "b": text}), &[]);
        let all = input.as_object_mut().unwrap();
        all.extend(more.as_object().unwrap().clone());
        input
    };
    let pair = json!({"dependentRequired": {"a": ["b"]}, "minProperties": 1});
    let own = json!({"allOf": [{"properties": {"a": {"maxLength": 2}}}]});
    for edition in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let named = |input: &Value, map: Option<Value>| unsaid(edition, input, map, None);
        let names = || Some(json!({"query": {"a": "a", "b": "b"}}));
        let said = unsaid_note;
        let map = |more: Value| named(&with(more), names());
        assert_eq!(map(pair.clone()), said("dependentRequired, minProperties"));
        assert_eq!(map(own.clone()), said("rules for a beside its own schema"));
        assert!(map(json!({"maxProperties": 2})).is_empty());

        let native = |more: Value| named(&object(json!({"query": with(more)}), &[]), None);
        let both = "dependentRequired in query, minProperties in query";
        assert_eq!(native(pair.clone()), said(both));
        let rules = "rules for a beside its own schema in query";
        assert_eq!(native(own.clone()), said(rules));
        assert!(native(json!({"maxProperties": 2})).is_empty());
    }
}

/// A body that is the whole input says all of it, whatever its schema is.
#[test]
fn a_mount_with_the_whole_input_as_its_body_leaves_nothing_unsaid() {
    let one = |name: &str| object(json!({name: {"type": "string"}}), &[name]);
    let union = json!({"oneOf": [one("card"), one("transfer")]});
    let text = json!({"type": "string", "enum": ["a", "b"]});
    for edition in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        for (input, media) in [
            (&union, "application/json"),
            (&text, "text/plain; charset=utf-8"),
        ] {
            let map = Some(json!(r#"{"body": $}"#));
            let none = unsaid(edition, input, map, Some((input, media, false)));
            assert!(none.is_empty(), "{none:?}");
        }
    }
}

/// The body is optional, and with a member beside it no caller sees when it is needed.
#[test]
fn a_mount_names_a_body_that_only_other_members_call_for() {
    let either = json!([{"required": ["a"]}, {"required": ["b"]}]);
    let mut input = input(json!({"anyOf": either}));
    input.as_object_mut().unwrap().remove("required");
    let text = json!({"type": "string"});
    let body = json!({"type": "object", "properties": {"a": text, "b": text}, "anyOf": either});
    for edition in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let map = || Some(json!({"query": {"tag": "tag"}, "body": "*"}));
        let notes = |required: bool| {
            let body = Some((&body, "application/json", required));
            unsaid(edition, &input, map(), body)
        };
        assert_eq!(
            notes(false),
            unsaid_note("need for a body beside other members")
        );
        assert!(notes(true).is_empty(), "{:?}", notes(true));
    }
}
