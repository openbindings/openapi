use dynamic_openapi_client::{Document as ClientDocument, Limits, inspect::Method};
use openapi_authoring_consumer::{BINDING, SOURCE, author, check_and_author, checked, offered};
use openbindings::{ConformantDocument, Document, JsonKind, JsonValue};
use openbindings_openapi::OpenApi;
use openbindings_source_pull::CancellationToken;

fn reload(text: &str) -> ConformantDocument {
    Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap()
}
/// Each target the pull reports, added or omitted, by its operation pointer.
fn targets(result: &openbindings_source_pull::PullResult) -> Vec<String> {
    let report: serde_json::Value = serde_json::from_str(&result.value().value().text()).unwrap();
    let mut targets: Vec<String> = report["additions"]["bindings"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, b)| {
            format!(
                "/paths/{}/{}",
                b["data"]["path"]
                    .as_str()
                    .unwrap()
                    .replace('~', "~0")
                    .replace('/', "~1"),
                b["data"]["method"].as_str().unwrap()
            )
        })
        .collect();
    for entry in report["report"]["omitted"].as_array().into_iter().flatten() {
        targets.push(entry["details"]["target"].as_str().unwrap().to_owned());
    }
    targets
}

const LOCATION: &str = "https://fixture.invalid/openapi.json";

/// Source data carrying the description as JSON text, a string `document`.
fn carrier(document: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "document": document,
        "location": LOCATION
    }))
    .unwrap()
}

/// Source data embedding the description as a JSON object, its text spliced in as
/// written so its numbers keep their exact values.
fn embedded(document: &str) -> String {
    format!(r#"{{"document":{document},"location":"{LOCATION}"}}"#)
}

#[tokio::test]
async fn public_check_pull_manual_authoring_and_exact_reload() {
    let description = r#"{"openapi":"3.1.2","x-exact":9007199254740993,"components":{"schemas":{"Opaque":{"$schema":"urn:example:unknown-dialect","const":9007199254740993}}},"paths":{"/a~b/c":{"get":{"operationId":"totally.different-É"}}}}"#;
    for (content, kind) in [
        (carrier(description), JsonKind::String),
        (embedded(description), JsonKind::Object),
    ] {
        authored_and_reloaded(&content, kind).await;
    }
}

async fn authored_and_reloaded(content: &str, kind: JsonKind) {
    let result = check_and_author(content, "/paths/~1a~0b~1c/get")
        .await
        .unwrap();
    assert!(result.text().contains("9007199254740993"));
    assert!(result.text().contains("urn:example:unknown-dialect"));
    let reloaded = reload(&result.text());
    let data = reloaded.source(SOURCE).unwrap().data().unwrap();
    // The OBI carries the source as authored: an embedded object stays an object, and its
    // own text is the description the client reads.
    let document = data.get("document").unwrap();
    assert_eq!(document.kind(), kind);
    let text = document.as_str().unwrap_or_else(|| document.text());
    let client = ClientDocument::parse(&*text, Some(LOCATION), Limits::default()).unwrap();
    let operation = client.operation("/a~b/c", Method::Get).unwrap();
    assert_eq!(operation.id().as_deref(), Some("totally.different-É"));
    assert_eq!(
        client.root().get("x-exact").unwrap().raw(),
        "9007199254740993"
    );
    let binding = reloaded.binding(BINDING).unwrap().data().unwrap();
    assert_eq!(
        binding.get("path").unwrap().as_str().as_deref(),
        Some("/a~b/c")
    );
    assert_eq!(
        binding.get("method").unwrap().as_str().as_deref(),
        Some("get")
    );
    // Independent manual OBI construction does not use what the pull offers.
    let entry = checked(&OpenApi::default(), content).await.unwrap();
    let manual = author(
        entry,
        JsonValue::parse(r#"{"path":"/a~b/c","method":"get"}"#).unwrap(),
    )
    .unwrap();
    let manual_reload = reload(&manual.text());
    let manual_binding = manual_reload.binding(BINDING).unwrap().data().unwrap();
    assert_eq!(
        manual_binding.get("path").unwrap().as_str().as_deref(),
        Some("/a~b/c")
    );
    assert_eq!(
        manual_binding.get("method").unwrap().as_str().as_deref(),
        Some("get")
    );
}
#[tokio::test]
async fn real_resource_recovery_from_public_packages() {
    use openbindings_openapi::{Options, ResourceInput};
    let data = carrier(
        r#"{"openapi":"3.1.2","paths":{"/mounted":{"$ref":"./paths.json#/components/pathItems/P"}}}"#,
    );
    let entry = checked(&OpenApi::default(), &data).await.unwrap();
    let partial = offered(&OpenApi::default(), &entry, CancellationToken::new())
        .await
        .unwrap();
    assert!(!partial.report().exhaustive());
    let mut options = Options::default();
    options.resources.push(
        ResourceInput::at(
            "https://fixture.invalid/paths.json",
            &br#"{"openapi":"3.1.2","components":{"pathItems":{"P":{"get":{}}}}}"#[..],
        )
        .unwrap(),
    );
    let full = offered(
        &OpenApi::new(options).unwrap(),
        &entry,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(full.report().exhaustive());
    assert_eq!(targets(&full), ["/paths/~1mounted/get"]);
    let selected = openapi_authoring_consumer::target(&full, "/paths/~1mounted/get").unwrap();
    let authored = author(entry, selected).unwrap();
    let reloaded = reload(&authored.text());
    let content = reloaded.source(SOURCE).unwrap().data().unwrap();
    let mut graph = dynamic_openapi_client::graph::DocumentBuilder::new(
        Limits::default(),
        dynamic_openapi_client::graph::GraphLimits::default(),
    );
    let location = content.get("location").unwrap().as_str().unwrap();
    let document = content.get("document").unwrap().as_str().unwrap();
    let entry = graph
        .add(ResourceInput::at(&location, document.as_bytes()).unwrap())
        .unwrap();
    graph
        .add(
            ResourceInput::at(
                "https://fixture.invalid/paths.json",
                &br#"{"openapi":"3.1.2","components":{"pathItems":{"P":{"get":{}}}}}"#[..],
            )
            .unwrap(),
        )
        .unwrap();
    let document = graph.build(entry).unwrap();
    let operation = document.operation("/mounted", Method::Get).unwrap();
    assert_eq!(operation.path(), "/mounted");
    assert_eq!(operation.value().raw(), "{}");
    assert_eq!(
        reloaded
            .binding(BINDING)
            .unwrap()
            .data()
            .unwrap()
            .get("path")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("/mounted")
    );
}

#[tokio::test]
async fn offered_neighbors_remain_preparable_after_manual_authoring_and_reload() {
    use dynamic_openapi_client::diagnostics::Code;
    for (path_item, target, method, expected_targets) in [
        (
            r#"{"get":{"operationId":"read"},"future":true}"#,
            "/paths/~1x/get",
            Method::Get,
            1,
        ),
        (
            r##"{"$ref":"#/components/pathItems/P","get":{"operationId":"outer"}}"##,
            "/paths/~1x/post",
            Method::Post,
            2,
        ),
    ] {
        let document = format!(
            r#"{{"openapi":"3.1.2","servers":[{{"url":"https://api.example"}}],"paths":{{"/x":{path_item}}},"components":{{"pathItems":{{"P":{{"get":{{"operationId":"inner"}},"post":{{"operationId":"create"}}}}}}}}}}"#
        );
        let content = carrier(&document);
        let entry = checked(&OpenApi::default(), &content).await.unwrap();
        let inventory = offered(&OpenApi::default(), &entry, CancellationToken::new())
            .await
            .unwrap();
        assert!(inventory.report().exhaustive());
        let reported = targets(&inventory);
        assert_eq!(reported.len(), expected_targets);
        assert!(reported.iter().any(|entry| entry == target));
        // The report includes known unsupported targets; authoring selects
        // the neighbor whose direct client preparation succeeds.
        let authored = check_and_author(&content, target).await.unwrap();
        let reloaded = reload(&authored.text());
        let data = reloaded.source(SOURCE).unwrap().data().unwrap();
        let document = data.get("document").unwrap().as_str().unwrap();
        let client = ClientDocument::parse(&*document, None, Limits::default()).unwrap();
        let operation = client.operation("/x", method.clone()).unwrap();
        let request = operation.request().prepare().unwrap();
        assert_eq!(request.method(), method);
        assert_eq!(request.target(), "https://api.example/x");
        if method == Method::Post {
            assert_eq!(
                client
                    .operation("/x", Method::Get)
                    .unwrap()
                    .request()
                    .prepare()
                    .unwrap_err()
                    .code(),
                Code::AmbiguousReference
            );
        }
    }
}
