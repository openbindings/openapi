//! Exercise the pinned SDK with an in-memory recording host.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;

use openbindings::{ConformantDocument, native_references as nd};
use openbindings_invocation::{BindingRequest, CancellationToken, OperationRequest};
use openbindings_openapi::{ErrorKind, KIND_31, OpenApi, Preflight};
use openbindings_source_pull::{
    PullError, PullFailure, PullRequest, PullValidationError, SourcePuller, SourcePullerExt,
};
use serde_json_compat::json;

const CONSUMER: &str = r#"{
    "openbindings":"0.2.0",
    "operations":{"write":{"$ref":"urn:catalog#/operations/original"}},
    "sources":{"api":{"$ref":"urn:catalog#/sources/original"}},
    "bindings":{"post":{"$ref":"urn:catalog#/bindings/original","x-keep":"here"}},
    "schemas":{"Input":{"properties":{"body":{"type":"number"}}}}
}"#;

fn proof(server: &str, media: &str) -> ConformantDocument {
    let carrier = json!({
        "openbindings":"0.2.0",
        "operations":{"original":{"aliases":["alias"],"input":{"$ref":"#/schemas/Input"}}},
        "schemas":{"Input":{"properties":{"body":{"type":"string"}}}},
        "sources":{"original":{"kind":KIND_31,"data":{"document":{
            "openapi":"3.1.2",
            "info":{"title":"Fixture","version":"1"},
            "servers":[{"url":server}],
            "paths":{"/notes":{"post":{
                "requestBody":{"content":{(media):{}}},
                "responses":{"204":{"description":"empty"}}
            }}}
        }}}},
        "bindings":{"original":{"operation":"write","source":"api","data":{
            "method":"post","path":"/notes","media":media
        }}}
    });
    nd::assess(
        CONSUMER.as_bytes(),
        vec![nd::NativeResource::Present {
            uri: "urn:catalog".into(),
            bytes: carrier.to_string().into_bytes(),
        }],
        nd::Limits::default(),
    )
    .unwrap()
    .conformant()
    .unwrap()
}

#[tokio::test]
async fn provider_and_prepared_source_retain_the_original_snapshot() {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let first = proof("https://first.invalid", "text/plain");
    let prepared = provider.prepare_source(first.source("api").unwrap(), &CancellationToken::new());
    let second = proof("https://second.invalid", "application/json");
    let invoker = sdk::operations(&provider);
    for document in [first.clone(), second, first] {
        let request = OperationRequest::operation(document, "alias");
        let (outputs, result) = sdk::operate(&invoker, request, &[r#"{"body":"ok"}"#]).await;
        result.unwrap();
        assert!(outputs.is_empty());
    }
    assert!(matches!(
        prepared.preflight_details("post", &CancellationToken::new()),
        Ok(Preflight::Ready)
    ));
    let sent = seen.borrow();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].target, "https://first.invalid/notes");
    assert_eq!(sent[0].body.as_deref(), Some("ok"));
    assert_eq!(sent[1].target, "https://second.invalid/notes");
    assert_eq!(sent[1].body.as_deref(), Some(r#""ok""#));
    assert_eq!(sent[0], sent[2]);
}

#[tokio::test]
async fn a_consumer_lookalike_cannot_generate_a_bogus_operation_repair() {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = BindingRequest::new(proof("https://example.invalid", "text/plain"), "post");
    let (result, diagnostic) = sdk::diagnosed(&provider, request, &[r#"{"body":1}"#]).await;
    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
    let diagnostic = diagnostic.unwrap();
    let why = sdk::openapi(&diagnostic);
    assert_eq!(why.remedy().kind(), "input");
    assert!(!why.to_string().contains("excludes a string"));
    assert!(seen.borrow().is_empty());
}

#[tokio::test]
async fn neither_pull_path_proposes_edits_to_a_reference_occurrence() {
    let provider = OpenApi::default();
    let document = proof("https://example.invalid", "text/plain");
    let request = PullRequest::new(document.clone(), "api");
    assert!(matches!(
        provider
            .pull_source(request.clone(), CancellationToken::new())
            .await,
        Err(PullError::Validation(
            PullValidationError::UnsupportedNativeReferences
        ))
    ));
    assert!(
        matches!(provider.handle_pull_source(request,CancellationToken::new()).await,
        Err(PullFailure::Operational(error)) if error.kind() == ErrorKind::Unsupported && error.code() == "native-reference-pull")
    );
    assert_eq!(document.as_bytes(), CONSUMER.as_bytes());
    let chain = document.native_chain(nd::Entry::Binding("post")).unwrap();
    let (uri, value) = chain.sites().last().unwrap();
    assert_eq!(uri, Some("urn:catalog"));
    assert_eq!(
        value
            .get("data")
            .unwrap()
            .get("path")
            .unwrap()
            .as_str()
            .as_deref(),
        Some("/notes")
    );
}

#[tokio::test]
async fn direct_pull_checks_source_and_binding_ownership_independently() {
    let provider = OpenApi::default();
    for bytes in [
        r##"{"openbindings":"0.2.0","operations":{},"sources":{"api":{"$ref":"#/x-api"}},"x-api":{"kind":"fixture"}}"##,
        r##"{"openbindings":"0.2.0","operations":{"run":{}},"sources":{"api":{"kind":"fixture"}},"bindings":{"b":{"$ref":"#/x-bind"}},"x-bind":{"operation":"run","source":"api"}}"##,
    ] {
        let document = nd::assess(bytes.as_bytes(), vec![], nd::Limits::default())
            .unwrap()
            .conformant()
            .unwrap();
        let request = PullRequest::new(document, "api");
        let outcome = provider
            .handle_pull_source(request, CancellationToken::new())
            .await;
        assert!(matches!(outcome, Err(PullFailure::Operational(error))
            if error.kind() == ErrorKind::Unsupported && error.code() == "native-reference-pull"));
    }
}
