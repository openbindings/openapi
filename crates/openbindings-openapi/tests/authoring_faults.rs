//! A pull names a fault in the description itself, says where it is and how to repair it.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_openapi::{KIND_20, KIND_31, KIND_32, OpenApi, Options, ResourceInput};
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
                message.ends_with("Correct the description at /paths/~1queries~1{id}/$ref."),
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
