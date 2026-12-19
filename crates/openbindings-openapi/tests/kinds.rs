//! The private kinds' labels and the retired labels, which every role refuses exactly
//! as it refuses any other unknown kind, before reading input.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, CanActOnKind, CancellationToken, OutputEvent,
};
use openbindings_kind_description::{
    CHECK_SOURCE, CheckResult, CheckSourceRequest, DescribeKindRequest, KindDescriptorExt,
    KindError, SourceCheckerExt,
};
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};
use std::{cell::Cell, rc::Rc, sync::Arc};

/// The 3.2 label that never shipped, retired for [`KIND_32`].
const RETIRED_32: &str = "local.openapi-3.2.r3";
/// The earlier private labels, which no role supports any longer.
const RETIRED: [&str; 5] = [
    "local.openapi-json-probe.r1",
    "local.openapi30-json-probe.r1",
    "local.openapi-3.1.r2",
    "local.openapi-3.0.r2",
    RETIRED_32,
];

fn description(version: &str, servers: &[&str]) -> String {
    json!({
        "openapi": version,
        "info": {"title": "Kinds", "version": "1"},
        "servers": servers.iter().map(|url| json!({"url": url})).collect::<Vec<_>>(),
        "paths": {"/ping": {"get": {"responses": {"204": {"description": "empty"}}}}}
    })
    .to_string()
}
fn counting_host(
    calls: Rc<Cell<usize>>,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let calls = calls.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |_, _| async move {
                        calls.set(calls.get() + 1);
                        let mut response = ResponseInput::new(
                            204,
                            vec![],
                            Arc::from([]),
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
async fn invoke<P: BindingInvoker>(
    provider: &P,
    kind: &str,
    data: &Value,
    context: Option<&Value>,
) -> Result<(), openbindings_invocation::InvocationError> {
    let request = sdk::request(
        kind,
        &data.to_string(),
        &json!({"path": "/ping", "method": "get"}),
        context,
    );
    sdk::values(provider, request, &["{}"]).await.map(|_| ())
}

#[tokio::test]
async fn the_labels_name_their_current_revisions() {
    assert_eq!(KIND_32, "local.openapi-3.2.r4");
    assert_eq!(KIND_31, "local.openapi-3.1.r3");
    assert_eq!(KIND_30, "local.openapi-3.0.r3");
    let provider = OpenApi::default();
    // Invocation needs a host; description, checking and pull do not.
    let invoker = OpenApi::default().with_transport(counting_host(Rc::default()));
    let pull = openbindings_source_pull::PULL_SOURCE;
    let call = openbindings_invocation::INVOKE_BINDING;
    for (listed, invokes) in [
        (
            provider.list_kinds(CancellationToken::new()).await.unwrap(),
            false,
        ),
        (
            invoker.list_kinds(CancellationToken::new()).await.unwrap(),
            true,
        ),
    ] {
        let kinds: Vec<_> = listed.iter().map(|k| k.kind().as_str().unwrap()).collect();
        assert_eq!(kinds, [KIND_31, KIND_30, KIND_32, KIND_20]);
        for summary in &listed {
            let supports: Vec<_> = summary.supports().map(|s| s.as_str().unwrap()).collect();
            let mut expected = vec![pull, CHECK_SOURCE];
            if invokes {
                expected.insert(0, call);
            }
            assert_eq!(supports, expected);
        }
    }
    for kind in [KIND_31, KIND_30, KIND_32, KIND_20] {
        assert!(!provider.can_act_on(kind));
        assert!(invoker.can_act_on(kind));
    }
    for kind in RETIRED {
        assert!(!provider.can_act_on(kind));
        assert!(!invoker.can_act_on(kind));
    }
}

#[tokio::test]
async fn routing_agrees_with_published_invocation_support() {
    let invoker = OpenApi::default().with_transport(counting_host(Rc::default()));
    let provider = OpenApi::default();
    let call = openbindings_invocation::INVOKE_BINDING;
    let invoker_listing = invoker.list_kinds(CancellationToken::new()).await.unwrap();
    let provider_listing = provider.list_kinds(CancellationToken::new()).await.unwrap();
    // The known kinds even if a broken listing omitted them, and kinds outside them.
    let known: Vec<String> = invoker_listing
        .iter()
        .map(|summary| summary.kind().as_str().unwrap().into_owned())
        .chain([KIND_31, KIND_30, KIND_32].map(str::to_owned))
        .chain(RETIRED.map(str::to_owned))
        .chain(["unknown.kind".to_owned()])
        .collect();
    for kind in &known {
        for (support, listing) in [
            (&invoker as &dyn CanActOnKind, &invoker_listing),
            (&provider, &provider_listing),
        ] {
            let in_listing = listing.iter().any(|summary| {
                summary.kind().as_str().as_deref() == Some(kind.as_str())
                    && summary.supports().any(|s| s == call)
            });
            assert_eq!(support.can_act_on(kind), in_listing, "{kind}");
        }
        let request = DescribeKindRequest::new(kind.as_str()).unwrap();
        let described = match invoker
            .describe_kind(request, CancellationToken::new())
            .await
        {
            Ok(description) => {
                assert_eq!(description.kind().as_str().as_deref(), Some(kind.as_str()));
                assert_eq!(description.invoke().is_some(), invoker.can_act_on(kind));
                description.supports().any(|s| s == call)
            }
            Err(_) => false,
        };
        assert_eq!(invoker.can_act_on(kind), described, "{kind}");
    }
    // Without a transport the description makes no invocation claim and no disclosure.
    for kind in [KIND_31, KIND_30, KIND_32] {
        let description = provider
            .describe_kind(
                DescribeKindRequest::new(kind).unwrap(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(description.invoke().is_none());
        assert!(!description.supports().any(|s| s == call));
    }
}

#[tokio::test]
async fn retired_labels_are_refused_as_unknown_kinds_before_any_work() {
    for (version, current) in [("3.2.1", KIND_32), ("3.1.2", KIND_31), ("3.0.4", KIND_30)] {
        let text = description(version, &["https://kinds.example.test"]);
        // Both the earlier carrier and the current one; neither is read under a retired label.
        let carriers = [
            json!({"document": text, "retrievalUri": "https://descriptions.example.invalid/api.json"}),
            json!({"document": text, "location": "https://descriptions.example.invalid/api.json"}),
            json!("not even a source data object"),
        ];
        let provider = OpenApi::default();
        let calls = Rc::new(Cell::new(0));
        let invoker = OpenApi::default().with_transport(counting_host(calls.clone()));
        // The same data under a current label works, and warms both caches.
        sdk::pulled(&provider, current, &carriers[1].to_string()).await;
        invoke(&invoker, current, &carriers[1], None).await.unwrap();
        assert_eq!(calls.get(), 1);
        for kind in RETIRED.into_iter().chain(["unknown.kind"]) {
            let description = provider
                .describe_kind(
                    DescribeKindRequest::new(kind).unwrap(),
                    CancellationToken::new(),
                )
                .await;
            let Err(KindError::Provider(error)) = description else {
                panic!("{kind} is described");
            };
            assert_eq!(error.code(), "unsupported-kind");
            for data in &carriers {
                let check = CheckSourceRequest::new(kind, Some(sdk::value(data)), None).unwrap();
                match provider.check_source(check, CancellationToken::new()).await {
                    Ok(CheckResult::Rejected(rejection)) => assert_eq!(
                        rejection.code().as_str().as_deref(),
                        Some("openbindings.openapi.unsupported-kind")
                    ),
                    _ => panic!("{kind} is checked"),
                }
                let document = sdk::empty(kind, &data.to_string());
                let error = sdk::pull(&provider, document, sdk::SOURCE)
                    .await
                    .err()
                    .map(sdk::operational)
                    .unwrap();
                assert_eq!(error.code(), "unsupported-kind");
                let invocation = invoke(&invoker, kind, data, None).await.unwrap_err();
                assert_eq!(invocation.code(), "ERR_REFUSED");
                assert!(invocation.data().is_none());
            }
        }
        assert_eq!(calls.get(), 1, "a refused kind never reaches the host");
    }
}

#[tokio::test]
async fn the_unreleased_32_r3_label_is_not_recognized() {
    // A 3.2 description names the current 3.2 kind, never the retired label.
    let text = description("3.2.1", &["https://kinds.example.test"]);
    assert_eq!(openbindings_openapi::kind_for(&text), Some(KIND_32));
    let provider = OpenApi::default();
    let calls = Rc::new(Cell::new(0));
    let invoker = OpenApi::default().with_transport(counting_host(calls.clone()));
    for listing in [
        provider.list_kinds(CancellationToken::new()).await.unwrap(),
        invoker.list_kinds(CancellationToken::new()).await.unwrap(),
    ] {
        assert!(
            listing
                .iter()
                .all(|summary| summary.kind().as_str().as_deref() != Some(RETIRED_32))
        );
    }
    // Neither the label nor a near spelling of either 3.2 label stands for the 3.2 kind.
    for kind in [
        RETIRED_32,
        "local.openapi-3.2.R3",
        "local.openapi-3.2.R4",
        "local.openapi-3.2",
        "local.openapi-3.2.r3 ",
    ] {
        assert!(!provider.can_act_on(kind), "{kind}");
        assert!(!invoker.can_act_on(kind), "{kind}");
    }
    // A 3.2 source that the current label reads is refused under the retired one by every
    // role, as an unknown kind.
    let data = json!({"document": text});
    let description = provider
        .describe_kind(
            DescribeKindRequest::new(RETIRED_32).unwrap(),
            CancellationToken::new(),
        )
        .await;
    let Err(KindError::Provider(error)) = description else {
        panic!("{RETIRED_32} is described");
    };
    assert_eq!(error.code(), "unsupported-kind");
    let check = CheckSourceRequest::new(RETIRED_32, Some(sdk::value(&data)), None).unwrap();
    match provider.check_source(check, CancellationToken::new()).await {
        Ok(CheckResult::Rejected(rejection)) => assert_eq!(
            rejection.code().as_str().as_deref(),
            Some("openbindings.openapi.unsupported-kind")
        ),
        _ => panic!("{RETIRED_32} is checked"),
    }
    let error = sdk::pull(
        &provider,
        sdk::empty(RETIRED_32, &data.to_string()),
        sdk::SOURCE,
    )
    .await
    .err()
    .map(sdk::operational)
    .unwrap();
    assert_eq!(error.code(), "unsupported-kind");
    let refused = invoke(&invoker, RETIRED_32, &data, None).await.unwrap_err();
    assert_eq!(refused.code(), "ERR_REFUSED");
    assert_eq!(calls.get(), 0);
    invoke(&invoker, KIND_32, &data, None).await.unwrap();
    assert_eq!(calls.get(), 1);
}

#[tokio::test]
async fn a_retired_or_unknown_kind_is_refused_while_input_stays_open() {
    // The call ends before any input is read: the sender is never closed.
    let text = description("3.1.2", &["https://kinds.example.test"]);
    let data = json!({"document": text}).to_string();
    let calls = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(counting_host(calls.clone()));
    for kind in RETIRED.into_iter().chain(["unknown.kind"]) {
        let request = sdk::request(
            kind,
            &data,
            &json!({"path": "/ping", "method": "get"}),
            None,
        );
        let call = provider.invoke(request, CancellationToken::new()).unwrap();
        let (_input, mut output) = call.split();
        let terminal = tokio::time::timeout(std::time::Duration::from_secs(5), output.next())
            .await
            .expect("a terminal while input is open");
        match terminal {
            Some(OutputEvent::Error(error)) => assert_eq!(error.code(), "ERR_REFUSED", "{kind}"),
            _ => panic!("{kind} is not refused"),
        }
    }
    assert_eq!(calls.get(), 0);
}

#[tokio::test]
async fn binding_data_the_kinds_cannot_act_on_is_refused_before_preparing_the_source() {
    // A source whose analysis would fail tells preparation apart: a refusal while input is
    // open, with the source never read, can only come from the binding data.
    let data = json!({"document": "{"}).to_string();
    let calls = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(counting_host(calls.clone()));
    for binding in [
        json!({"path": "/ping", "method": "get", "faliure": ["404"]}),
        json!({"path": "/ping", "method": "get", "output": "$ +"}),
        json!({"path": "/ping", "method": "get", "input": "{'path': $"}),
        json!({"path": "/ping", "method": "get", "failure": "$status = "}),
        json!({"path": "/ping", "method": "GET"}),
    ] {
        let request = sdk::request(KIND_31, &data, &binding, None);
        let call = provider.invoke(request, CancellationToken::new()).unwrap();
        let (_input, mut output) = call.split();
        let terminal = tokio::time::timeout(std::time::Duration::from_secs(5), output.next())
            .await
            .expect("a terminal while input is open");
        match terminal {
            Some(OutputEvent::Error(error)) => {
                assert_eq!(error.code(), "ERR_REFUSED", "{binding}");
            }
            _ => panic!("{binding} is not refused"),
        }
    }
    assert_eq!(calls.get(), 0);
}
