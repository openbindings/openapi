//! A pull names a fault in the description itself, says where it is and how to repair it.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_openapi::{
    KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, RefusalClass, ResourceInput,
};
use sdk::{Call, TestCall};
use serde_json_compat::{Value, json};

const LOCATION: &str = "https://descriptions.example.invalid/root.json";

fn split(version: &str, reference: Value) -> Value {
    json!({"openapi":version,"info":{"title":"Split","version":"1"},
    "servers":[{"url":"https://api.example.test"}],
    "paths":{
        "/health":{"get":{"operationId":"health","responses":{"204":{"description":"ok"}}}},
        "/queries/{id}":{"$ref":reference}
    }})
}
async fn report(provider: &OpenApi, kind: &str, api: &Value) -> Value {
    let pulled = sdk::pull_new(provider, kind, &sdk::source_data(api, Some(LOCATION))).await;
    sdk::result_json(&pulled.ok().unwrap().result)["report"].clone()
}
fn query() -> Value {
    json!({"get":{"operationId":"readQuery","parameters":[
        {"name":"id","in":"path","required":true,"schema":{"type":"string"}}],
        "responses":{"204":{"description":"ok"}}}})
}
fn supplied(files: &[(&str, &Value)]) -> OpenApi {
    let mut options = Options::default();
    options.resources = files
        .iter()
        .map(|(name, value)| {
            let uri = format!("https://descriptions.example.invalid/{name}");
            ResourceInput::at(&uri, value.to_string().into_bytes()).unwrap()
        })
        .collect();
    OpenApi::new(options).unwrap()
}

#[tokio::test]
async fn a_malformed_path_reference_is_reported_as_a_fault_in_the_document() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        for (reference, cause) in [
            (
                json!("./paths/queries_{id}.yml"),
                r#""{" is not allowed in a URI. Write the reference as "./paths/queries_%7Bid%7D.yml"."#,
            ),
            (
                json!("./paths/one query.yml"),
                r#"" " is not allowed in a URI. Write the reference as "./paths/one%20query.yml"."#,
            ),
            (
                json!(r".\paths\query.yml"),
                r#""\\" is not allowed in a URI. Write the reference as "./paths/query.yml"."#,
            ),
            (
                json!("./paths/100%.yml"),
                r#""./paths/100%.yml" is not a valid URI reference."#,
            ),
            (json!(7), "a reference must be text."),
        ] {
            let api = split(version, reference.clone());
            let report = report(&OpenApi::default(), kind, &api).await;
            // The rest of the document is still offered.
            assert_eq!(report["added"].as_array().unwrap().len(), 1, "{report}");
            // An unread path already kept the inventory open, which is what stops a refresh
            // from pruning a working binding. Naming the fault leaves that alone.
            assert_eq!(report["exhaustive"], false, "{report}");
            let omitted = report["omitted"].as_array().unwrap();
            assert_eq!(omitted.len(), 1, "{reference}: {report}");
            let entry = &omitted[0];
            assert_eq!(entry["status"], "invalid", "{entry}");
            assert_eq!(
                entry["reasonCode"],
                "openbindings.openapi.path-item-reference-malformed"
            );
            let details = &entry["details"];
            assert_eq!(details["path"], "/queries/{id}");
            assert_eq!(details["target"], "/paths/~1queries~1{id}");
            assert_eq!(details["declaration"], "/paths/~1queries~1{id}/$ref");
            assert_eq!(
                details["remedy"],
                json!({"kind":"description","target":"/paths/~1queries~1{id}/$ref"})
            );
            let message = entry["message"].as_str().unwrap();
            assert!(message.contains(cause), "{message}");
            assert!(message.contains(r#""/queries/{id}""#), "{message}");
            assert!(
                message.ends_with("Correct the description at \"/paths/~1queries~1{id}/$ref\"."),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn a_malformed_path_reference_in_yaml_is_reported_beside_missing_files() {
    // As OpenProject writes them: one file is only missing, and two names hold braces.
    let api = json!(
        r#"
openapi: 3.2.0
info: {title: Projects, version: "1"}
paths:
  "/queries/{id}":
    $ref: "./paths/query.yml"
  "/queries/filter_instance_schemas/{id}":
    $ref: "./paths/queries_filter_instance_schemas_{id}.yml"
  "/work_packages/schemas/{identifier}":
    $ref: "./paths/work_packages_schemas_{identifier}.yml"
"#
    );
    let report = report(&OpenApi::default(), KIND_32, &api).await;
    let omitted = report["omitted"].as_array().unwrap();
    let codes: Vec<_> = (omitted.iter())
        .map(|entry| {
            (
                entry["details"]["path"].as_str(),
                entry["reasonCode"].as_str(),
            )
        })
        .collect();
    let malformed = Some("openbindings.openapi.path-item-reference-malformed");
    assert_eq!(
        codes,
        [
            (
                Some("/queries/{id}"),
                Some("openbindings.openapi.path-item-resource-missing")
            ),
            (Some("/queries/filter_instance_schemas/{id}"), malformed),
            (Some("/work_packages/schemas/{identifier}"), malformed),
        ],
        "{report}"
    );
}

#[tokio::test]
async fn a_malformed_reference_in_another_file_names_that_file() {
    let outer = json!({"openapi":"3.1.2","info":{"title":"Paths","version":"1"},
        "components":{"pathItems":{"Query":{"$ref":"deeper_{id}.json"}}}});
    let provider = supplied(&[("paths.json", &outer)]);
    let report = report(
        &provider,
        KIND_31,
        &split("3.1.2", json!("paths.json#/components/pathItems/Query")),
    )
    .await;
    let entry = &report["omitted"][0];
    assert_eq!(entry["status"], "invalid", "{report}");
    let message = entry["message"].as_str().unwrap();
    assert!(
        message.ends_with(
            r#"Correct "/components/pathItems/Query/$ref" in "https://descriptions.example.invalid/paths.json"."#
        ),
        "{message}"
    );
}

#[tokio::test]
async fn an_escaped_path_reference_pulls_cleanly() {
    // The repair the message gives reaches a file whose name holds the braces.
    let provider = supplied(&[("paths/queries_%7Bid%7D.json", &query())]);
    let api = split("3.1.2", json!("./paths/queries_%7Bid%7D.json"));
    let report = report(&provider, KIND_31, &api).await;
    assert_eq!(report["exhaustive"], true, "{report}");
    assert_eq!(report["omitted"], json!([]), "{report}");
    assert_eq!(report["added"].as_array().unwrap().len(), 2, "{report}");
}

fn swagger(base_path: Value) -> Value {
    let get = |id: &str| json!({"get":{"operationId":id,"responses":{"204":{"description":"ok"}}}});
    json!({"swagger":"2.0","info":{"title":"Forge","version":"1"},
        "host":"forge.example.test","schemes":["https"],"basePath":base_path,
        "paths":{"/version":get("version"),"/users":get("users"),
            // Another file is missing too. The base path is still the cause.
            "/orgs":{"get":{"operationId":"orgs","produces":["application/json"],
                "responses":{"200":{"description":"ok","schema":{"$ref":"orgs.json#/List"}}}}}}})
}

#[tokio::test]
async fn an_unusable_base_path_is_the_one_cause_named_for_every_operation() {
    for (base_path, cause) in [
        (
            json!("{{AppSubUrl | JSEscape}}/api/v1"),
            r#"The description's basePath "{{AppSubUrl | JSEscape}}/api/v1" does not start with "/"."#,
        ),
        (
            json!("api/v1"),
            r#"The description's basePath "api/v1" does not start with "/"."#,
        ),
        (
            json!("/api#v1"),
            r##"The description's basePath "/api#v1" holds "#", which a path cannot contain."##,
        ),
        (json!(1), "The description's basePath must be text."),
    ] {
        let api = swagger(base_path.clone());
        let report = report(&OpenApi::default(), KIND_20, &api).await;
        assert_eq!(report["added"], json!([]), "{report}");
        let omitted = report["omitted"].as_array().unwrap();
        assert_eq!(omitted.len(), 3, "{report}");
        for entry in omitted {
            assert_eq!(entry["status"], "invalid", "{entry}");
            assert_eq!(
                entry["reasonCode"],
                "openbindings.openapi.base-path-unusable"
            );
            assert_eq!(
                entry["details"]["remedy"],
                json!({"kind":"description","target":"/basePath"})
            );
            // One sentence for all of them, which lets a reader show it once.
            assert_eq!(entry["message"], omitted[0]["message"]);
        }
        let message = omitted[0]["message"].as_str().unwrap();
        assert!(message.starts_with(cause), "{message}");
        assert!(
            message.ends_with("Correct the description at \"/basePath\"."),
            "{message}"
        );
        // A saved binding gets the same cause, and no request is attempted.
        let request = sdk::request(
            KIND_20,
            &sdk::source_data(&api, Some(LOCATION)),
            &json!({"path":"/version","method":"get"}),
            None,
        );
        let Ok(Call::Refused(why)) = OpenApi::default().call_result(&request, None).await else {
            panic!("expected a refusal for {base_path}")
        };
        assert_eq!(why.code(), "base-path-unusable");
        assert!(why.to_string().contains(cause), "{why}");
    }
}

/// Swagger 2.0 `basePath` has no templating, so its braces are text of the path (OA20-033).
#[tokio::test]
async fn a_usable_base_path_pulls_cleanly() {
    for base_path in ["/api/v1", "/{tenant}/v1"] {
        let mut api = swagger(json!(base_path));
        api["paths"].as_object_mut().unwrap().remove("/orgs");
        let report = report(&OpenApi::default(), KIND_20, &api).await;
        assert_eq!(report["exhaustive"], true, "{report}");
        assert_eq!(report["omitted"], json!([]), "{report}");
        assert_eq!(report["added"].as_array().unwrap().len(), 2, "{report}");
    }
}

/// Three operations at two paths, and the kind that reads them.
fn editions() -> [(&'static str, Value); 4] {
    let operation = |id: &str, parameters: Value| json!({"operationId":id,"parameters":parameters,"responses":{"204":{"description":"ok"}}});
    [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.0"),
    ]
    .map(|(kind, version)| {
        let mut id = json!({"name":"id","in":"path","required":true});
        let mut api = json!({"info":{"title":"Pots","version":"1"}});
        if kind == KIND_20 {
            id["type"] = json!("string");
            api["swagger"] = json!(version);
            api["host"] = json!("pots.example.test");
            api["schemes"] = json!(["https"]);
        } else {
            id["schema"] = json!({"type":"string"});
            api["openapi"] = json!(version);
            api["servers"] = json!([{"url":"https://pots.example.test"}]);
        }
        api["paths"] = json!({
            "/health":{"get":operation("health", json!([]))},
            "/pots/{id}":{"get":operation("readPot", json!([id])),"delete":operation("breakPot", json!([id]))}});
        (kind, api)
    })
}
/// The report of a pull of `api` into the document that first pulled `before`.
async fn again(kind: &str, before: &Value, api: &Value) -> Value {
    let provider = OpenApi::default();
    let first = sdk::pull_new(&provider, kind, &sdk::source_data(before, Some(LOCATION))).await;
    let mut document: Value =
        serde_json_compat::from_str(&first.ok().unwrap().document.value().text()).unwrap();
    document["sources"][sdk::SOURCE]["data"]["document"] = api.clone();
    let pulled = sdk::pull_document(
        &provider,
        sdk::conformant(&document.to_string()),
        sdk::SOURCE,
    )
    .await;
    sdk::result_json(&pulled.ok().unwrap().result)["report"].clone()
}
fn unmatched(report: &Value) -> usize {
    (report["existing"].as_array().unwrap().iter())
        .filter(|entry| entry["status"] == "unmatched")
        .count()
}

#[tokio::test]
async fn a_place_that_could_hold_an_operation_keeps_the_pull_from_being_exhaustive() {
    let pots = "/pots/{id}";
    type Change = Box<dyn Fn(&mut Value)>;
    let renamed = |from: &'static str, to: &'static str| -> Change {
        Box::new(move |paths: &mut Value| {
            let item = paths.as_object_mut().unwrap().remove(from).unwrap();
            paths[to] = item;
        })
    };
    let replaced =
        |value: Value| -> Change { Box::new(move |paths: &mut Value| paths[pots] = value.clone()) };
    // What changes under `paths`, how many bindings lose their target, and what is said.
    let faults: Vec<(Change, usize, &str, &str)> = vec![
        (
            renamed(pots, "pots/{id}"),
            2,
            r#"The key "pots/{id}" under "paths" does not start with "/", so it is not a path."#,
            "/paths/pots~1{id}",
        ),
        (
            renamed(pots, "{{prefix}}/pots/{id}"),
            2,
            r#"The key "{{prefix}}/pots/{id}" under "paths" does not start with "/""#,
            "/paths/{{prefix}}~1pots~1{id}",
        ),
        (
            Box::new(|paths: &mut Value| *paths = json!({"$ref":"./paths.yml"})),
            3,
            r#""paths" holds a "$ref", which OpenAPI does not follow there."#,
            "/paths/$ref",
        ),
        (
            Box::new(|paths: &mut Value| *paths = json!(null)),
            3,
            r#""paths" is not an object."#,
            "/paths",
        ),
        (
            Box::new(move |paths: &mut Value| {
                let get = paths[pots].as_object_mut().unwrap().remove("get").unwrap();
                paths[pots]["GET"] = get;
            }),
            1,
            r#"The path "/pots/{id}" holds "GET". OpenAPI writes that method "get"."#,
            "/paths/~1pots~1{id}/GET",
        ),
        (
            Box::new(move |paths: &mut Value| {
                let get = paths[pots].as_object_mut().unwrap().remove("get").unwrap();
                paths[pots]["fetch"] = get;
            }),
            1,
            r#"The path "/pots/{id}" holds "fetch", which this OpenAPI version does not define there."#,
            "/paths/~1pots~1{id}/fetch",
        ),
        (
            replaced(json!({"$ref":"#/info"})),
            2,
            r#"The path "/pots/{id}" holds "title", which this OpenAPI version does not define there."#,
            "/paths/~1pots~1{id}/$ref",
        ),
        (
            replaced(json!({"$ref":"#/x-note"})),
            2,
            r#"The "$ref" of the path "/pots/{id}" leads to an object that declares no operation."#,
            "/paths/~1pots~1{id}/$ref",
        ),
        // These bindings are not unmatched, but another one could be.
        (
            replaced(json!({"$ref":"#/x-nowhere"})),
            0,
            r#"The "$ref" of the path "/pots/{id}" leads to no path item."#,
            "/paths/~1pots~1{id}/$ref",
        ),
        (
            replaced(json!(null)),
            0,
            r#"The path "/pots/{id}" does not hold an object."#,
            "/paths/~1pots~1{id}",
        ),
        (
            Box::new(move |paths: &mut Value| paths[pots]["get"] = json!(null)),
            0,
            r#"In the path "/pots/{id}", "get" does not hold an object."#,
            "/paths/~1pots~1{id}/get",
        ),
    ];
    for (kind, api) in editions() {
        for (change, lost, cause, pointer) in &faults {
            let mut now = api.clone();
            now["x-note"] = json!({"description":"Not a path item."});
            change(&mut now["paths"]);
            let report = again(kind, &api, &now).await;
            assert_eq!(report["exhaustive"], false, "{kind} {cause}: {report}");
            assert_eq!(unmatched(&report), *lost, "{kind} {cause}: {report}");
            // An entry the kind ignores is no fault of the document.
            assert_eq!(report["omitted"], json!([]), "{kind} {cause}: {report}");
            let limitation = &report["limitation"];
            let message = limitation["message"].as_str().unwrap();
            assert!(message.contains(cause), "{kind}: {message}");
            assert!(
                message.ends_with(&format!("Correct the description at \"{pointer}\".")),
                "{kind}: {message}"
            );
            assert_eq!(
                limitation["details"]["remedy"],
                json!({"kind":"description","target":pointer})
            );
            // A first pull still offers every operation it could read.
            if now["paths"]["/health"].is_object() {
                let first = self::report(&OpenApi::default(), kind, &now).await;
                let added = first["added"].as_array().unwrap();
                assert!(
                    added.iter().any(|a| a["operation"] == "health"),
                    "{kind} {cause}: {first}"
                );
            }
        }
        // Many such places are counted, not all spelled out.
        let mut now = api.clone();
        for n in 0..5 {
            now["paths"][format!("p{n}")] = json!({});
        }
        let report = again(kind, &api, &now).await;
        let message = report["limitation"]["message"].as_str().unwrap();
        assert!(
            message.contains(r#""p2""#) && !message.contains(r#""p3""#),
            "{message}"
        );
        assert!(
            message.contains("There are 2 more such places."),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_path_beside_paths_keeps_the_pull_from_being_exhaustive() {
    let pots = "/pots/{id}";
    for (kind, api) in editions() {
        // As one indent too few in YAML leaves it.
        let mut now = api.clone();
        now[pots] = now["paths"].as_object_mut().unwrap().remove(pots).unwrap();
        let report = again(kind, &api, &now).await;
        assert_eq!(unmatched(&report), 2, "{kind}: {report}");
        assert_eq!(report["exhaustive"], false, "{kind}: {report}");
        assert_eq!(report["omitted"], json!([]), "{kind}: {report}");
        let message = report["limitation"]["message"].as_str().unwrap();
        assert!(
            message.ends_with(
                r#"The description holds "/pots/{id}" beside "paths". A path belongs under "paths". Correct the description at "/~1pots~1{id}"."#
            ),
            "{kind}: {message}"
        );
    }
}

#[tokio::test]
async fn a_description_without_paths_does_not_show_that_bound_operations_are_gone() {
    for (kind, api) in editions() {
        let mut now = api.clone();
        let paths = now.as_object_mut().unwrap().remove("paths").unwrap();
        // With nothing bound there is nothing to lose, and 3.1 allows this.
        let first = report(&OpenApi::default(), kind, &now).await;
        assert_eq!(first["exhaustive"], true, "{kind}: {first}");
        for misspelled in [false, true] {
            if misspelled {
                now["Paths"] = paths.clone();
            }
            let report = again(kind, &api, &now).await;
            assert_eq!(report["exhaustive"], false, "{kind}: {report}");
            assert_eq!(unmatched(&report), 3, "{kind}: {report}");
            let message = report["limitation"]["message"].as_str().unwrap();
            assert!(
                message.contains(
                    r#"The description has no "paths", which does not show that the operations of existing bindings were removed. If they were, write "paths": {}."#
                ),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn operations_that_were_removed_leave_an_exhaustive_pull() {
    let pots = "/pots/{id}";
    for (kind, api) in editions() {
        let mut documents = Vec::new();
        let mut changed = |lost: usize, change: &dyn Fn(&mut Value)| {
            let mut now = api.clone();
            change(&mut now["paths"]);
            documents.push((lost, now));
        };
        changed(0, &|_: &mut Value| {});
        changed(3, &|paths: &mut Value| *paths = json!({}));
        changed(2, &|paths: &mut Value| {
            paths.as_object_mut().unwrap().remove(pots);
        });
        changed(2, &|paths: &mut Value| paths[pots] = json!({}));
        changed(1, &|paths: &mut Value| {
            paths[pots].as_object_mut().unwrap().remove("get");
        });
        // Extensions, and text or lists beside the operations, hold no operation.
        changed(1, &|paths: &mut Value| {
            paths[pots].as_object_mut().unwrap().remove("get");
            paths[pots]["x-internal"] = json!({"get":{}});
            paths[pots]["description"] = json!("One pot.");
            paths[pots]["tags"] = json!(["pots"]);
            paths["x-groups"] = json!({"pots":{"get":{}}});
        });
        // A referenced Path Item may hold no operation, as one written in place may.
        let mut shared = api.clone();
        shared["x-shared"] = json!({"description":"Shared.", "parameters":[]});
        shared["paths"][pots] = json!({"$ref":"#/x-shared"});
        documents.push((2, shared));
        if [KIND_31, KIND_32].contains(&kind) {
            let mut component = api.clone();
            component["components"] = json!({"pathItems":{"pots":{"summary":"Pots."}}});
            component["paths"][pots] = json!({"$ref":"#/components/pathItems/pots"});
            documents.push((2, component));
        }
        for (lost, now) in documents {
            let report = again(kind, &api, &now).await;
            assert_eq!(report["exhaustive"], true, "{kind}: {report}");
            assert!(report.get("limitation").is_none(), "{kind}: {report}");
            assert_eq!(unmatched(&report), lost, "{kind}: {report}");
        }
    }
}

/// `responses` that is no object is the description's defect (OA20-010, OA31-023), and it is said
/// so at every operation holding one while the others stay.
#[tokio::test]
async fn responses_of_another_shape_are_the_descriptions_defect() {
    for (kind, member, version) in [
        (KIND_20, "swagger", "2.0"),
        (KIND_30, "openapi", "3.0.4"),
        (KIND_31, "openapi", "3.1.2"),
        (KIND_32, "openapi", "3.2.0"),
    ] {
        for bad in [json!([]), json!("ok"), json!(null), json!(204)] {
            let mut api = json!({
                "info":{"title":"Things","version":"1"},
                "paths":{"/bad":{"get":{"operationId":"bad","responses":bad}},
                    "/good":{"get":{"operationId":"good","responses":{"204":{"description":"ok"}}}}}
            });
            api[member] = json!(version);
            if member == "swagger" {
                api["host"] = json!("api.example.test");
                api["schemes"] = json!(["https"]);
            } else {
                api["servers"] = json!([{"url":"https://api.example.test"}]);
            }
            let request = sdk::request(
                kind,
                &sdk::source_data(&api, None),
                &json!({"path":"/bad","method":"get"}),
                None,
            );
            let Ok(Call::Refused(why)) = OpenApi::default().call_result(&request, None).await
            else {
                panic!("expected a refusal: {version} {bad}")
            };
            assert_eq!(
                why.class(),
                Some(RefusalClass::Unusable),
                "{version} {bad}: {why}"
            );
            assert!(
                why.to_string().contains("OA31-023"),
                "{version} {bad}: {why}"
            );
            let report = report(&OpenApi::default(), kind, &api).await;
            assert_eq!(report["added"].as_array().unwrap().len(), 1, "{report}");
            assert_eq!(report["omitted"].as_array().unwrap().len(), 1, "{report}");
        }
    }
}
