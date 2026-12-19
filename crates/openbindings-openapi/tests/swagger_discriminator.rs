//! Swagger 2.0 authoring notices for the discriminators a request body schema reaches. A
//! pull reports a discriminator its schema's `required` does not list, and a definition name
//! that the entry document and the declaring resource both define with an inheriting
//! definition, on the added and the existing entry of each target whose body reaches it.
//! Other targets, schemas only a response reaches and other editions get none. Nothing here
//! is fetched or sent.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_openapi::{KIND_20, KIND_31, OpenApi, Options, ResourceInput};
use serde_json_compat::{Value, json};

const NOT_REQUIRED: &str = "openbindings.openapi.discriminator-not-required";
const SHARED: &str = "openbindings.openapi.discriminator-name-shared";
const ENTRY: &str = "https://descriptions.example.invalid/pets/root.json";
const PETS: &str = "https://descriptions.example.invalid/pets/pets.json";
const ZOO: &str = "https://descriptions.example.invalid/pets/zoo.json";

fn to(name: &str) -> Value {
    json!({"$ref": format!("#/definitions/{name}")})
}

fn read_only() -> Value {
    json!({"type": "integer", "readOnly": true})
}

/// A schema discriminating by `petType`, with `required` when one is given.
fn base(required: Option<Value>) -> Value {
    let mut base = json!({"type": "object", "discriminator": "petType",
        "properties": {"petType": {"type": "string"}}});
    if let Some(required) = required {
        base["required"] = required;
    }
    base
}

/// A definition inheriting `parent`, with `properties` of its own.
fn inheriting(parent: Value, properties: Value) -> Value {
    json!({"allOf": [parent, {"properties": properties}]})
}

fn post(schema: Value) -> Value {
    json!({"post": {
        "parameters": [{"in": "body", "name": "body", "required": true, "schema": schema}],
        "responses": {"204": {"description": "ok"}}
    }})
}

fn swagger(definitions: Value, paths: Value) -> Value {
    json!({
        "swagger": "2.0",
        "info": {"title": "Pets", "version": "1"},
        "host": "fields.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "produces": ["application/json"],
        "definitions": definitions,
        "paths": paths
    })
}

fn plain() -> Value {
    json!({"type": "object", "properties": {"petType": {"type": "string"}}})
}

/// A checked pull of `document`'s source under `options`.
async fn pulled(options: Options, document: openbindings::ConformantDocument) -> sdk::Pulled {
    let provider = OpenApi::new(options).unwrap();
    match sdk::pull_document(&provider, document, sdk::SOURCE).await {
        Ok(pulled) => pulled,
        Err(_) => panic!("the pull fails"),
    }
}

/// Each notice of a pull's report whose code starts with a discriminator code, with the
/// report part holding its entry, the path that entry's binding targets and its code. A
/// code that extends one of them shows up in the summary as itself.
fn notices(pulled: &sdk::Pulled) -> Vec<(String, String, String, Value)> {
    let result = sdk::result_json(&pulled.result);
    let document: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    let mut found = Vec::new();
    for part in ["added", "existing"] {
        for entry in result["report"][part].as_array().into_iter().flatten() {
            let Some(binding) = entry["binding"].as_str() else {
                continue;
            };
            let path = document["bindings"][binding]["data"]["path"]
                .as_str()
                .unwrap();
            for notice in entry["notices"].as_array().into_iter().flatten() {
                let code = notice["code"].as_str().unwrap_or_default();
                if [NOT_REQUIRED, SHARED].iter().any(|c| code.starts_with(c)) {
                    let (part, path, code) = row(part, path, code);
                    found.push((part, path, code, notice.clone()));
                }
            }
        }
    }
    found
}

/// The part, path and code of each notice, sorted.
fn summary(found: &[(String, String, String, Value)]) -> Vec<(String, String, String)> {
    let mut summary: Vec<_> = (found.iter())
        .map(|(part, path, code, _)| (part.clone(), path.clone(), code.clone()))
        .collect();
    summary.sort();
    summary
}

fn row(part: &str, path: &str, code: &str) -> (String, String, String) {
    (part.to_owned(), path.to_owned(), code.to_owned())
}

/// A discriminator its schema's `required` does not list, or lists without it, is reported on
/// each target whose body reaches it through a reference, `properties` or `allOf`, with a
/// remedy naming the schema, on the added entry and again on the existing one, whose status
/// stays current. A listed discriminator, a body without one, one only a response reaches,
/// an unreached definition and an OpenAPI 3.1 discriminator are not reported.
#[tokio::test]
async fn a_swagger_discriminator_missing_from_required_is_reported_where_a_body_reaches_it() {
    let pack = || json!({"packSize": read_only()});
    let doc = swagger(
        json!({
            "Listed": base(Some(json!(["petType"]))),
            "ListedDog": inheriting(to("Listed"), pack()),
            "Unlisted": base(None),
            "UnlistedDog": inheriting(to("Unlisted"), pack()),
            "Other": base(Some(json!(["name"]))),
            "Unused": base(None),
            "UnusedDog": inheriting(to("Unused"), pack()),
            "Reply": base(None)
        }),
        json!({
            "/listed": post(to("Listed")),
            "/unlisted": post(to("Unlisted")),
            "/other": post(to("Other")),
            "/held": post(json!({"allOf": [
                {"type": "object", "properties": {"pet": to("Unlisted")}}
            ]})),
            "/plain": post(plain()),
            "/replies": {"get": {"responses": {
                "200": {"description": "ok", "schema": to("Reply")}
            }}}
        }),
    );
    let data = sdk::source_data(&doc, None);
    let first = pulled(Options::default(), sdk::empty(KIND_20, &data)).await;
    let found = notices(&first);
    let expected = |part| {
        ["/held", "/other", "/unlisted"]
            .map(|path| row(part, path, NOT_REQUIRED))
            .to_vec()
    };
    assert_eq!(summary(&found), expected("added"), "{found:?}");
    for (_, path, _, notice) in &found {
        let schema = match path.as_str() {
            "/other" => "/definitions/Other",
            _ => "/definitions/Unlisted",
        };
        let message = notice["message"].as_str().unwrap();
        assert!(message.contains(&format!("{schema:?}")), "{message}");
        assert!(message.contains(r#""petType""#), "{message}");
        assert_eq!(
            notice["details"]["remedy"],
            json!({"kind": "description", "target": schema}),
            "{notice}"
        );
    }

    let second = pulled(Options::default(), first.document).await;
    let again = notices(&second);
    assert_eq!(summary(&again), expected("existing"), "{again:?}");
    let report = sdk::result_json(&second.result)["report"].clone();
    assert_eq!(report["added"], json!([]), "{report}");
    for entry in report["existing"].as_array().unwrap() {
        if entry.get("binding").is_some() {
            assert_eq!(entry["status"], "current", "{entry}");
        }
    }

    let openapi = json!({
        "openapi": "3.1.2",
        "info": {"title": "Pets", "version": "1"},
        "servers": [{"url": "https://fields.example.test"}],
        "components": {"schemas": {"Pet": {"type": "object",
            "discriminator": {"propertyName": "petType"},
            "properties": {"petType": {"type": "string"}}}}},
        "paths": {"/pets": {"post": {
            "requestBody": {"required": true, "content": {"application/json": {
                "schema": {"$ref": "#/components/schemas/Pet"}
            }}},
            "responses": {"204": {"description": "ok"}}
        }}}
    });
    let data = sdk::source_data(&openapi, None);
    let other = pulled(Options::default(), sdk::empty(KIND_31, &data)).await;
    assert!(sdk::binding_for(&other.result, "/pets", "post").is_some());
    assert!(notices(&other).is_empty());
}

/// A definition name that the entry document and the supplied resource declaring a
/// discriminator both define is reported when both definitions inherit the discriminating
/// schema. The notice names the entry document's definition, which a call reads, and holds
/// no comparison of the two. Two definitions that resolve to one site, through the same
/// target or a reference from one to the other, are not reported. A name one document alone
/// defines, a definition of either document that does not inherit the schema, a
/// discriminator of the entry document and a body without one are not reported either. A
/// discriminator that the resource's schema leaves out of `required` is reported without a
/// remedy. Each notice appears on the added entry and again on the existing one, and none
/// names a resource's location.
#[tokio::test]
async fn a_swagger_definition_name_both_documents_define_is_reported_for_the_entry_definition() {
    let pet = json!({"$ref": format!("{PETS}#/definitions/Pet")});
    let dog = json!({"$ref": format!("{PETS}#/definitions/Dog")});
    let resource = json!({
        "swagger": "2.0",
        "info": {"title": "Pet models", "version": "1"},
        "paths": {},
        "definitions": {
            "Pet": base(Some(json!(["petType"]))),
            "Loose": base(None),
            "Dog": inheriting(to("Pet"), json!({"packSize": read_only()})),
            "Hound": to("Dog"),
            "Twin": inheriting(to("Pet"), json!({"packSize": read_only()})),
            "Kept": inheriting(to("Pet"), json!({"badge": read_only()})),
            "Cat": {"type": "object", "properties": {"claws": read_only()}},
            "Fox": inheriting(to("Pet"), json!({"tail": read_only()})),
            "Bird": inheriting(to("Pet"), json!({"wings": read_only()}))
        }
    });
    let doc = swagger(
        json!({
            "Dog": dog.clone(),
            "Hound": dog,
            "Twin": inheriting(pet.clone(), json!({"packSize": read_only()})),
            "Kept": inheriting(pet.clone(), json!({"badge": {"type": "integer"}})),
            "Cat": inheriting(pet.clone(), json!({"claws": {"type": "integer"}})),
            "Fox": {"type": "object", "properties": {"tail": read_only()}},
            "Animal": {"type": "object", "discriminator": "kind", "required": ["kind"],
                "properties": {"kind": {"type": "string"}}},
            "Lion": inheriting(to("Animal"), json!({"mane": read_only()}))
        }),
        json!({
            "/pets": post(pet),
            "/loose": post(json!({"$ref": format!("{PETS}#/definitions/Loose")})),
            "/animals": post(to("Animal")),
            "/plain": post(plain())
        }),
    );
    let mut options = Options::default();
    let bytes = resource.to_string().into_bytes();
    options.resources = vec![ResourceInput::at(PETS, bytes).unwrap()];
    let data = sdk::source_data(&doc, Some(ENTRY));
    let first = pulled(options.clone(), sdk::empty(KIND_20, &data)).await;
    let found = notices(&first);
    let expected = |part| {
        vec![
            row(part, "/loose", NOT_REQUIRED),
            row(part, "/pets", SHARED),
            row(part, "/pets", SHARED),
        ]
    };
    assert_eq!(summary(&found), expected("added"), "{found:?}");
    let mut named = Vec::new();
    for (_, _, code, notice) in &found {
        assert!(
            !notice.to_string().contains("descriptions.example.invalid"),
            "{notice}"
        );
        let message = notice["message"].as_str().unwrap();
        let details = &notice["details"];
        assert!(details.get("remedy").is_none(), "{notice}");
        if code == NOT_REQUIRED {
            assert!(message.contains(r#""/definitions/Loose""#), "{message}");
            // A call selects only among the entry document's definitions.
            let selects = "Only a value naming an inheriting definition of the entry document";
            assert!(message.contains(selects), "{message}");
            continue;
        }
        assert!(details.get("comparison").is_none(), "{notice}");
        assert!(!message.contains("inherit"), "{message}");
        let entry = details["entryDefinition"].as_str().unwrap();
        let name = entry.strip_prefix("/definitions/").unwrap();
        assert!(message.contains(&format!("{name:?}")), "{message}");
        named.push(entry.to_owned());
    }
    named.sort();
    assert_eq!(named, ["/definitions/Kept", "/definitions/Twin"]);

    let second = pulled(options, first.document).await;
    let again = notices(&second);
    assert_eq!(summary(&again), expected("existing"), "{again:?}");
}

/// A body reaching discriminators in two supplied resources gets a notice for each name the
/// entry document shares with the resource declaring that discriminator. A definition in the
/// other resource that inherits the first resource's schema is never matched against it.
#[tokio::test]
async fn a_swagger_shared_name_is_matched_only_in_the_resource_declaring_the_discriminator() {
    let pet = json!({"$ref": format!("{PETS}#/definitions/Pet")});
    let zoo = json!({"$ref": format!("{ZOO}#/definitions/Zoo")});
    let pets = json!({
        "swagger": "2.0",
        "info": {"title": "Pet models", "version": "1"},
        "paths": {},
        "definitions": {
            "Pet": base(Some(json!(["petType"]))),
            "Twin": inheriting(to("Pet"), json!({"packSize": read_only()}))
        }
    });
    let zoos = json!({
        "swagger": "2.0",
        "info": {"title": "Zoo models", "version": "1"},
        "paths": {},
        "definitions": {
            "Zoo": {"type": "object", "discriminator": "kind", "required": ["kind"],
                "properties": {"kind": {"type": "string"}}},
            "Cub": inheriting(to("Zoo"), json!({"age": read_only()})),
            "Dog": inheriting(pet.clone(), json!({"packSize": read_only()}))
        }
    });
    let doc = swagger(
        json!({
            "Dog": inheriting(pet.clone(), json!({"badge": read_only()})),
            "Twin": inheriting(pet.clone(), json!({"packSize": read_only()})),
            "Cub": inheriting(zoo.clone(), json!({"age": read_only()}))
        }),
        json!({
            "/visits": post(json!({"type": "object",
                "properties": {"pet": pet, "zoo": zoo}}))
        }),
    );
    let mut options = Options::default();
    options.resources = vec![
        ResourceInput::at(PETS, pets.to_string().into_bytes()).unwrap(),
        ResourceInput::at(ZOO, zoos.to_string().into_bytes()).unwrap(),
    ];
    let data = sdk::source_data(&doc, Some(ENTRY));
    let first = pulled(options, sdk::empty(KIND_20, &data)).await;
    let found = notices(&first);
    let expected = vec![
        row("added", "/visits", SHARED),
        row("added", "/visits", SHARED),
    ];
    assert_eq!(summary(&found), expected, "{found:?}");
    let mut pairs: Vec<_> = (found.iter())
        .map(|(.., notice)| {
            let details = &notice["details"];
            (
                details["entryDefinition"].as_str().unwrap().to_owned(),
                details["otherDefinition"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    pairs.sort();
    let pair = |name: &str| {
        let at = format!("/definitions/{name}");
        (at.clone(), at)
    };
    assert_eq!(pairs, [pair("Cub"), pair("Twin")], "{found:?}");
}
