//! Source data: `document` embedded as an object or as JSON or YAML text, `location` as its
//! identity and reference base, and the forms this implementation refuses.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvoker, OperationRequest};
use openbindings_openapi::{
    ErrorKind, KIND_30, KIND_31, OpenApi, Options, RefusalClass, ResourceInput, ResourceLayout,
    check_description_yaml,
};
use sdk::{Call, TestCall};
use std::{cell::RefCell, rc::Rc, sync::Arc};

const LOCATION: &str = "https://descriptions.example.invalid/catalog/root.json";
/// An entry document whose spacing and number spellings a re-serialization would change.
fn embedded(version: &str) -> String {
    format!(
        r#"{{ "openapi" : "{version}",
  "info": {{"title": "Embedded", "version": "1"}},
  "x-exact": 9007199254740993, "x-ratio": 1.50, "x-tiny": 1E-400,
  "servers": [{{"url": "https://embedded.example.test"}}],
  "paths": {{
    "/items/{{id}}": {{"get": {{
      "parameters": [{{"name": "id", "in": "path", "required": true, "schema": {{"type": "string"}}}}],
      "responses": {{"200": {{"description": "JSON", "content": {{"application/json": {{}}}}}}}}
    }}}},
    "/mounted": {{"$ref": "./parts.json#/Mounted"}}
  }}
}}"#
    )
}
/// A supplied fragment bundle holding the mounted Path Item, beside the entry document.
fn options(version: &str) -> Options {
    let edition = if version.starts_with("3.0") {
        Edition::OpenApi30
    } else {
        Edition::OpenApi31
    };
    let mut options = Options::default();
    options.resources = vec![
        ResourceInput::at(
            "https://descriptions.example.invalid/catalog/parts.json",
            &br#"{"Mounted":{"get":{"responses":{"204":{"description":"empty"}}}}}"#[..],
        )
        .unwrap()
        .layout(ResourceLayout::new().protocol(
            "/Mounted",
            ReferenceKind::PathItem,
            edition,
        )),
    ];
    options
}
/// A source of `kind`: its label and its data's JSON text.
#[derive(Clone)]
struct Source {
    kind: &'static str,
    data: String,
}
fn source(kind: &'static str, data: &str) -> Source {
    Source {
        kind,
        data: data.to_owned(),
    }
}
/// The native error code of a pull of `src` that fails.
async fn pull_error(provider: &OpenApi, src: &Source) -> &'static str {
    sdk::pull(provider, sdk::empty(src.kind, &src.data), sdk::SOURCE)
        .await
        .err()
        .map(sdk::operational)
        .unwrap()
        .code()
}
/// Records the exact entry-document text the client analyzed, then answers 200 `null`.
type Seen = Rc<RefCell<Vec<(String, String)>>>;
fn host(
    seen: Seen,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> + Clone
{
    move |request, cancellation| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.borrow_mut().push((
                request.target().to_owned(),
                request.operation().value().source().to_owned(),
            ));
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    |_, _| async {
                        let mut response = ResponseInput::new(
                            200,
                            vec![Header::new("content-type", "application/json")],
                            Arc::from(&b"null"[..]),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            upload: UploadState::Complete,
                            response: Some(response),
                            error_detail: None,
                        }
                    },
                )
                .await
        })
    }
}
async fn call<P: BindingInvoker>(
    provider: P,
    source: &Source,
    path: &str,
    input: &str,
) -> Result<Vec<String>, openbindings_invocation::InvocationError> {
    let binding = serde_json_compat::json!({"path":path,"method":"get"});
    let request = sdk::request(source.kind, &source.data, &binding, None);
    sdk::values(&provider, request, &[input]).await
}

#[tokio::test]
async fn an_embedded_document_reaches_the_client_as_its_exact_json_text() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let document = embedded(version);
        let content = format!(r#"{{"document": {document}, "location": "{LOCATION}"}}"#);
        let src = source(kind, &content);
        // `location` is the base for the relative Path Item reference.
        let provider = OpenApi::new(options(version)).unwrap();
        let pulled = sdk::pull_new(&provider, kind, &src.data)
            .await
            .ok()
            .unwrap();
        assert!(pulled.exhaustive());
        assert_eq!(pulled.targets(), 2);
        // The pull leaves the source data unchanged, embedded object included.
        let saved = pulled.text();
        let reloaded = sdk::conformant(&saved);
        assert_eq!(
            reloaded.source(sdk::SOURCE).unwrap().data().unwrap().text(),
            src.data
        );
        let key = reloaded
            .bindings()
            .unwrap()
            .into_iter()
            .find(|b| {
                b.data().unwrap().get("path").unwrap().as_str().as_deref() == Some("/items/{id}")
            })
            .unwrap()
            .operation_key()
            .into_owned();
        let seen = Seen::default();
        let provider = OpenApi::new(options(version))
            .unwrap()
            .with_transport(host(seen.clone()));
        let invoker = sdk::operations(&provider);
        let request = OperationRequest::operation(reloaded, key);
        let (values, outcome) = sdk::operate(&invoker, request, &[r#"{"id":"box-7"}"#]).await;
        assert_eq!(values, ["null"]);
        outcome.unwrap();
        let seen = seen.borrow();
        assert_eq!(seen[0].0, "https://embedded.example.test/items/box-7");
        // Exactly the member's text: spacing, `9007199254740993`, `1.50` and `1E-400`.
        assert_eq!(seen[0].1, document);
    }
}

#[tokio::test]
async fn document_text_and_an_embedded_object_describe_the_same_operations() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let document = embedded(version);
        let as_text = serde_json_compat::json!({"document": document, "location": LOCATION});
        let text_source = source(kind, &as_text.to_string());
        let object_source = source(
            kind,
            &format!(r#"{{"location":"{LOCATION}","document":{document}}}"#),
        );
        let provider = OpenApi::new(options(version)).unwrap();
        let inspect = |src: Source| {
            let provider = &provider;
            async move {
                sdk::pulled(provider, src.kind, &src.data)
                    .await
                    .value()
                    .value()
                    .text()
                    .into_owned()
            }
        };
        assert_eq!(
            inspect(text_source.clone()).await,
            inspect(object_source.clone()).await
        );
        for src in [&text_source, &object_source] {
            let seen = Seen::default();
            let provider = OpenApi::new(options(version))
                .unwrap()
                .with_transport(host(seen.clone()));
            assert_eq!(
                call(&provider, src, "/items/{id}", r#"{"path":{"id":"a"}}"#)
                    .await
                    .unwrap(),
                ["null"]
            );
            assert_eq!(
                call(&provider, src, "/mounted", "{}").await.unwrap(),
                ["null"]
            );
            assert_eq!(seen.borrow()[0].1, document);
        }
    }
}

#[tokio::test]
async fn yaml_document_text_uses_scalar_keys_as_written() {
    let yaml = include_str!("fixtures/minimal-31.yaml");
    let yaml = yaml.replace("\"200\"", "200");
    for (kind, text) in [
        (KIND_31, yaml.to_owned()),
        (KIND_30, yaml.replace("3.1.2", "3.0.4")),
    ] {
        let src = source(
            kind,
            &serde_json_compat::json!({"document": text}).to_string(),
        );
        sdk::pull(
            &OpenApi::default(),
            sdk::empty(kind, &src.data),
            sdk::SOURCE,
        )
        .await
        .unwrap();
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        assert_eq!(
            call(&provider, &src, "/items", "{}").await.unwrap(),
            ["null"]
        );
        assert_eq!(seen.borrow().len(), 1);
    }
}

#[tokio::test]
async fn plain_untagged_yaml_merge_key_reports_line_and_path_on_each_read() {
    // OA31-012 and OA30-008. The `--from` reader can check the original spelling before
    // normalizing. Both invocation source forms must report the same authored location.
    let yaml = include_str!("fixtures/minimal-31.yaml");
    let extension = "x-key/~:\n  - note: << # This scalar is a value.\n    \"<<\": ok\n  - ? !!str <<\n    : ok\n    ? <<\n    : refuse\n";
    let location_data = format!(r#"{{"location":"{LOCATION}"}}"#);
    for (kind, text) in [
        (KIND_31, yaml.to_owned()),
        (KIND_30, yaml.replace("3.1.2", "3.0.4")),
    ] {
        let line = text.lines().count() + 6;
        let text = text + extension;
        let fragment = format!(r#"line {line}, path "/x-key~1~0/1/<<""#);
        let error = check_description_yaml(text.as_bytes(), &Default::default()).unwrap_err();
        assert_eq!(error.code(), "yaml-merge-key");
        assert!(error.to_string().contains(&fragment), "{error}");
        let embedded_data = serde_json_compat::json!({"document": text}).to_string();
        let mut options = Options::default();
        options
            .location_documents
            .insert(LOCATION.to_owned(), Arc::from(text.as_bytes()));
        let checker = OpenApi::new(options).unwrap();
        let seen = Seen::default();
        let provider = checker.with_transport(host(seen.clone()));
        for (data, code, class) in [
            (&embedded_data, "yaml-merge-key", RefusalClass::NotValid),
            (
                &location_data,
                "location-document-unusable",
                RefusalClass::Unusable,
            ),
        ] {
            let binding = serde_json_compat::json!({"path":"/items","method":"get"});
            let request = sdk::request(kind, data, &binding, None);
            let Call::Refused(why) = provider.call_result(&request, None).await.unwrap() else {
                panic!("expected a source refusal");
            };
            assert_eq!((why.code(), why.class()), (code, Some(class)));
            let message = why.message().unwrap();
            assert!(message.contains(&fragment), "{message}");
            assert!(message.ends_with("Expand the merge."), "{message}");
            // The step as printed. The literal keys quoted or tagged above stay.
            let expanded = text.replace("    ? <<\n    : refuse\n", "    refuse: true\n");
            assert!(check_description_yaml(expanded.as_bytes(), &Default::default()).is_ok());
            assert_eq!(
                call(&provider, &source(kind, data), "/items", "{}")
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED"
            );
        }
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn a_location_without_a_document_is_never_fetched() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let src = source(kind, &format!(r#"{{"location":"{LOCATION}"}}"#));
        // Even bytes supplied at that very identity do not stand in for `document`.
        let mut supplied = options(version);
        supplied
            .resources
            .push(ResourceInput::at(LOCATION, embedded(version).into_bytes()).unwrap());
        let checker = OpenApi::new(supplied.clone()).unwrap();
        assert_eq!(
            sdk::rejection(&checker, kind, &src.data).await,
            "openbindings.openapi.document-retrieval-unimplemented"
        );
        assert_eq!(
            pull_error(&checker, &src).await,
            "document-retrieval-unimplemented"
        );
        let seen = Seen::default();
        let provider = OpenApi::new(supplied)
            .unwrap()
            .with_transport(host(seen.clone()));
        assert_eq!(
            call(&provider, &src, "/items/{id}", r#"{"path":{"id":"a"}}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn data_members_and_forms_outside_the_kind_are_refused() {
    let text = serde_json_compat::to_string(&embedded("3.1.2")).unwrap();
    let object = embedded("3.1.2");
    for (content, kind, code) in [
        ("null".to_owned(), "invalid", "expected-object"),
        (r#""text""#.to_owned(), "invalid", "expected-object"),
        ("{}".to_owned(), "invalid", "document-required"),
        (
            r#"{"document":7}"#.to_owned(),
            "invalid",
            "document-invalid",
        ),
        (
            r#"{"document":null}"#.to_owned(),
            "invalid",
            "document-invalid",
        ),
        (
            r#"{"document":[]}"#.to_owned(),
            "invalid",
            "document-invalid",
        ),
        (
            r#"{"document":"\ud800"}"#.to_owned(),
            "invalid",
            "document-invalid",
        ),
        // Source data is closed: the earlier carrier's identity member, like any member the
        // kinds do not define, makes the data not valid under the kind.
        (
            format!(r#"{{"document":{text},"retrievalUri":"{LOCATION}"}}"#),
            "invalid",
            "undefined-member",
        ),
        (
            format!(r#"{{"document":{object},"surprise":true}}"#),
            "invalid",
            "undefined-member",
        ),
        // An extension member alone is no source either.
        (
            r#"{"x-generated-by":"fixture"}"#.to_owned(),
            "invalid",
            "document-required",
        ),
        (
            format!(r#"{{"document":{text},"document":{text}}}"#),
            "invalid",
            "duplicate-member",
        ),
        (
            format!(r#"{{"document":{object},"location":17}}"#),
            "invalid",
            "location-invalid",
        ),
        (
            r#"{"location":17}"#.to_owned(),
            "invalid",
            "location-invalid",
        ),
        // `location` is an absolute URI: a relative reference, or one with a fragment,
        // is not one, whether or not `document` is present.
        (
            format!(r#"{{"document":{object},"location":"catalog/root.json"}}"#),
            "invalid",
            "location-invalid",
        ),
        (
            format!(r#"{{"document":{object},"location":"/catalog/root.json"}}"#),
            "invalid",
            "location-invalid",
        ),
        (
            format!(
                r#"{{"document":{object},"location":"//descriptions.example.invalid/root.json"}}"#
            ),
            "invalid",
            "location-invalid",
        ),
        (
            format!(r#"{{"document":{object},"location":"{LOCATION}#root"}}"#),
            "invalid",
            "location-invalid",
        ),
        (
            format!(r#"{{"document":{object},"location":"https://bad host/root.json"}}"#),
            "invalid",
            "location-invalid",
        ),
        (
            r#"{"location":"catalog/root.json"}"#.to_owned(),
            "invalid",
            "location-invalid",
        ),
        // A location holding userinfo is not valid under the kind (OA31-010).
        (
            format!(
                r#"{{"document":{object},"location":"https://user@descriptions.example.invalid/root.json"}}"#
            ),
            "invalid",
            "location-invalid",
        ),
        (
            format!(
                r#"{{"document":{object},"location":"https://user:pw@descriptions.example.invalid/root.json"}}"#
            ),
            "invalid",
            "location-invalid",
        ),
        // An embedded document is read as JSON, so its duplicate members stay unusable.
        (
            r#"{"document":{"openapi":"3.1.2","openapi":"3.1.2","paths":{}}}"#.to_owned(),
            "invalid",
            "document-admission",
        ),
    ] {
        // Every rejection is the kind's or this implementation's refusal of the entry.
        let checker = OpenApi::new(options("3.1.2")).unwrap();
        assert_eq!(
            sdk::rejection(&checker, KIND_31, &content).await,
            format!("openbindings.openapi.{code}"),
            "{content}"
        );
        // Data that repeats a member name or holds an unpaired surrogate escape makes no
        // conformant document (OpenBindings OBI-01), so no binding can be invoked with it.
        let document = format!(
            r#"{{"openbindings":"0.2.0","operations":{{"t":{{}}}},"sources":{{"api":{{"kind":"{KIND_31}","data":{content}}}}},"bindings":{{"t":{{"operation":"t","source":"api","data":{{"path":"/items/{{id}}","method":"get"}}}}}}}}"#
        );
        if !sdk::is_conformant(&document) {
            assert!(
                JsonValue::parse(&content).is_ok_and(|v| v.has_duplicate_names())
                    || content.contains("\\ud800"),
                "{content}"
            );
            continue;
        }
        let src = source(KIND_31, &content);
        // A pull fails with the same code, invalid data apart from what is unsupported.
        let error = sdk::pull(&checker, sdk::empty(KIND_31, &content), sdk::SOURCE)
            .await
            .err()
            .map(sdk::operational)
            .unwrap();
        assert_eq!(error.code(), code, "{content}");
        let expected = match kind {
            "invalid" => ErrorKind::InvalidInput,
            _ => ErrorKind::Unsupported,
        };
        assert_eq!(error.kind(), expected, "{content}");
        let seen = Seen::default();
        let provider = OpenApi::new(options("3.1.2"))
            .unwrap()
            .with_transport(host(seen.clone()));
        assert_eq!(
            call(&provider, &src, "/items/{id}", r#"{"path":{"id":"a"}}"#)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert!(seen.borrow().is_empty());
    }
}

/// The provider's own error of a source check that fails operationally.
async fn check_failure(checker: &OpenApi, kind: &str, data: &str) -> openbindings_openapi::Error {
    use openbindings_kind_description::{
        CancellationToken, CheckFailure, CheckSourceRequest, KindError, SourceCheckerExt,
    };
    let request =
        CheckSourceRequest::new(kind, Some(JsonValue::parse(data).unwrap()), None).unwrap();
    match checker
        .check_source(request, CancellationToken::new())
        .await
    {
        Err(KindError::Provider(CheckFailure::Operational(error))) => error,
        Ok(_) => panic!("the source is accepted"),
        Err(_) => panic!("the check fails without an operational failure"),
    }
}

#[tokio::test]
async fn an_exhausted_client_budget_is_an_operational_failure_not_a_verdict() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let document = serde_json_compat::json!({
            "openapi": version,
            "info": {"title": "Budgets", "version": "1"},
            "servers": [{"url": "https://budgets.example.test"}],
            "paths": {"/items/{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                "responses": {"200": {"description": "JSON", "content": {"application/json": {}}}}
            }}}
        });
        let data = serde_json_compat::json!({"document": document.to_string()}).to_string();
        let src = source(kind, &data);
        // An entry longer than the client's document budget, though within source_bytes,
        // and an operation whose description exceeds the client's descriptor budget.
        let mut small_document = Options::default();
        small_document.limits.document_bytes = 64;
        let mut small_description = Options::default();
        small_description.limits.descriptor_work = 2;
        for (options, code) in [
            (small_document, "document-limit"),
            (small_description, "description-limit"),
        ] {
            let checker = OpenApi::new(options.clone()).unwrap();
            let error = check_failure(&checker, kind, &data).await;
            assert_eq!(
                (error.kind(), error.code()),
                (ErrorKind::Limit, code),
                "{version}"
            );
            let error = sdk::pull(&checker, sdk::empty(kind, &data), sdk::SOURCE)
                .await
                .err()
                .map(sdk::operational)
                .unwrap();
            assert_eq!(
                (error.kind(), error.code()),
                (ErrorKind::Limit, code),
                "{version}"
            );
            let seen = Seen::default();
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(host(seen.clone()));
            assert_eq!(
                call(&provider, &src, "/items/{id}", r#"{"path":{"id":"a"}}"#)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED"
            );
            assert!(seen.borrow().is_empty());
        }
    }
}

#[test]
fn merge_key_refusals_count_all_untagged_keys() {
    let mut yaml = String::from("x-items:\n");
    for _ in 0..13 {
        yaml.push_str("  - <<: {}\n    quoted: {'<<': literal}\n    value: <<\n");
    }
    let error = check_description_yaml(yaml.as_bytes(), &Default::default()).unwrap_err();
    assert!(
        error.to_string().contains(
            r#"13 plain, untagged YAML keys "<<", the first at line 2, path "/x-items/0/<<""#
        ),
        "{error}"
    );
    assert!(check_description_yaml(b"x: {'<<': literal, value: <<}", &Default::default()).is_ok());
}
