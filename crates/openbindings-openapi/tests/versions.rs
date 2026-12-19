//! Second-edition acceptance: author-owned fixtures and literal wire expectations.
#[path = "support/listener.rs"]
mod listener;
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::{Document, JsonValue};
use openbindings_openapi::{Error, KIND_30, KIND_31, OpenApi, Options, ResourceInput};
use openbindings_source_pull::{PullError, SourcePuller};
use sdk::Pulled;
const SIMPLE: &str = r#"{"openapi":"3.0.4","info":{"title":"Version test","version":"1"},"servers":[{"url":"https://version.example.invalid"}],"paths":{"/ping":{"get":{"responses":{"204":{"description":"No entity"}}}}}}"#;
fn json(t: &str) -> JsonValue {
    JsonValue::parse(t).unwrap()
}
/// A source of `kind`: its label and its data's JSON text.
#[derive(Clone)]
struct Source {
    kind: String,
    data: String,
}
fn source(kind: &str, text: &str) -> Source {
    Source {
        kind: kind.into(),
        data: serde_json_compat::json!({"document":text}).to_string(),
    }
}
/// Pull `src` into a document holding only it.
async fn synth<P: SourcePuller<Error = Error>>(
    provider: P,
    src: &Source,
) -> Result<Pulled, PullError<Error>> {
    sdk::pull_new(&provider, &src.kind, &src.data).await
}
#[tokio::test]
async fn correct_editions_and_kind_sensitive_cache() {
    let provider = OpenApi::default();
    for (kind, version, other) in [(KIND_30, "3.0.4", KIND_31), (KIND_31, "3.1.2", KIND_30)] {
        let src = source(kind, &SIMPLE.replace("3.0.4", version));
        assert_eq!(synth(&provider, &src).await.ok().unwrap().targets(), 1);
        assert!(synth(&provider, &src).await.ok().unwrap().complete());
        let wrong = Source {
            kind: other.into(),
            ..src.clone()
        }; // Identical data text.
        assert!(synth(&provider, &wrong).await.is_err());
        assert!(synth(&provider, &src).await.is_ok());
    }
}

use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, CancellationToken, Context, InvocationError,
    OperationRequest,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
fn transport(
    count: Rc<Cell<usize>>,
    targets: Rc<RefCell<Vec<String>>>,
    status: u16,
    body: &'static str,
    state: BodyState,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancel| {
        let count = count.clone();
        let targets = targets.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancel,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        count.set(count.get() + 1);
                        targets.borrow_mut().push(wire.target().to_owned());
                        let mut response = ResponseInput::new(
                            status,
                            vec![Header::new("content-type", "application/json")],
                            Arc::from(body.as_bytes()),
                            state,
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
fn request(src: &Source, path: &str, method: &str, context: Option<&JsonValue>) -> BindingRequest {
    let binding = serde_json_compat::json!({"path":path,"method":method}).to_string();
    let document = sdk::document(&src.kind, Some(&src.data), Some(&binding));
    let request = BindingRequest::new(document, sdk::BINDING);
    match context {
        Some(context) => request.with_context(Context::try_from(context.clone()).unwrap()),
        None => request,
    }
}
async fn invoke<P: BindingInvoker>(
    provider: P,
    src: &Source,
    path: &str,
    method: &str,
    inputs: &[&str],
    context: Option<&JsonValue>,
) -> Result<Vec<JsonValue>, InvocationError> {
    let request = request(src, path, method, context);
    let (values, outcome) = sdk::drive(&provider, request, inputs).await;
    if outcome.is_err() {
        assert!(values.is_empty(), "failure emitted output");
    }
    outcome?;
    Ok(values.iter().map(|v| json(v)).collect())
}
#[tokio::test]
async fn preflight_predicts_nothing_needed_without_dispatch() {
    // An unsecured target with one server needs no context: the checked preflight admits
    // the request and returns no challenge, without dispatching.
    let count = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(transport(
        count.clone(),
        Rc::new(RefCell::new(Vec::new())),
        204,
        "",
        BodyState::Complete,
    ));
    let src = source(KIND_30, SIMPLE);
    let preflight = |control| provider.preflight(request(&src, "/ping", "get", None), control);
    assert!(
        preflight(CancellationToken::new())
            .unwrap()
            .await
            .unwrap()
            .is_none()
    );
    let control = CancellationToken::new();
    control.cancel();
    assert_eq!(
        preflight(control).unwrap().await.unwrap_err().code(),
        "ERR_CANCELLED"
    );
    assert_eq!(count.get(), 0);
}

#[tokio::test]
async fn kinds_are_advertised_and_crossed_editions_never_dispatch() {
    // Label and point values are asserted with the retired labels in `kinds.rs`.
    let count = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(transport(
        count.clone(),
        Default::default(),
        204,
        "",
        BodyState::Complete,
    ));
    use openbindings_kind_description::KindDescriptorExt;
    let listed = provider.list_kinds(CancellationToken::new()).await.unwrap();
    let kinds: Vec<_> = listed.iter().map(|k| k.kind().as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            KIND_31,
            KIND_30,
            openbindings_openapi::KIND_32,
            openbindings_openapi::KIND_20
        ]
    );
    for (kind, version, other) in [(KIND_30, "3.0.4", KIND_31), (KIND_31, "3.1.2", KIND_30)] {
        let src = source(kind, &SIMPLE.replace("3.0.4", version));
        invoke(&provider, &src, "/ping", "get", &["{}"], None)
            .await
            .unwrap();
        let before = count.get();
        let wrong = Source {
            kind: other.into(),
            ..src.clone()
        };
        assert_eq!(
            invoke(&provider, &wrong, "/ping", "get", &["{}"], None)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert_eq!(count.get(), before);
        invoke(&provider, &src, "/ping", "get", &["{}"], None)
            .await
            .unwrap();
    }
    for kind in [KIND_31, KIND_30, "unknown.kind"] {
        for version in ["2.0", "3.2.0"] {
            let src = source(kind, &SIMPLE.replace("3.0.4", version));
            let before = count.get();
            assert!(synth(&provider, &src).await.is_err());
            assert!(
                invoke(&provider, &src, "/ping", "get", &["{}"], None)
                    .await
                    .is_err()
            );
            assert_eq!(count.get(), before);
        }
    }
    for version in ["3.0.0", "3.0.3"] {
        let src = source(KIND_30, &SIMPLE.replace("3.0.4", version));
        assert!(synth(&provider, &src).await.ok().unwrap().complete());
        invoke(&provider, &src, "/ping", "get", &["{}"], None)
            .await
            .unwrap();
    }
}
#[tokio::test]
async fn a_schema_is_carried_only_under_a_supported_lexical_schema_dialect() {
    const OLD: &str = "http://json-schema.org/draft-07/schema#";
    const OPAQUE: &str = "https://schemas.example.invalid/custom";
    const OAS: &str = "https://spec.openapis.org/oas/3.1/dialect/base";
    const DATED_OAS: &str = "https://spec.openapis.org/oas/3.1/dialect/2024-11-10";
    const MODERN: &str = "https://json-schema.org/draft/2020-12/schema";
    // Whether the parameter's own schema is carried, and whether every schema it reaches
    // is: the component it refers to is read under the document's default dialect.
    for (default, local, reference, carried, lossless) in [
        (Some(OLD), None, true, false, false),
        (None, Some(OLD), true, false, false),
        (Some(OPAQUE), None, false, false, false),
        (None, Some(OPAQUE), false, false, false),
        (Some(OAS), None, true, true, true),
        (None, Some(DATED_OAS), true, true, true),
        (Some(MODERN), None, true, true, true),
        (Some(OLD), Some(MODERN), true, true, false),
        (Some(MODERN), Some(OLD), true, false, false),
    ] {
        let mut api: serde_json_compat::Value = serde_json_compat::from_str(SIMPLE).unwrap();
        api["openapi"] = "3.1.2".into();
        if let Some(dialect) = default {
            api["jsonSchemaDialect"] = dialect.into();
        }
        api["components"] = serde_json_compat::json!({"schemas":{"Count":{"type":"integer"}}});
        let mut schema = serde_json_compat::json!({"type":"string"});
        if reference {
            schema["$ref"] = "#/components/schemas/Count".into();
        }
        if let Some(dialect) = local {
            schema["$schema"] = dialect.into();
        }
        api["paths"]["/ping"]["get"]["parameters"] = serde_json_compat::json!([
            {"name":"limit","in":"query","schema":schema}
        ]);
        let src = source(KIND_31, &api.to_string());
        let calls = Rc::new(Cell::new(0));
        let targets = Rc::new(RefCell::new(Vec::new()));
        let provider = OpenApi::default().with_transport(transport(
            calls.clone(),
            targets.clone(),
            204,
            "",
            BodyState::Complete,
        ));
        let case = format!("default={default:?}, local={local:?}");
        let report = synth(&provider, &src).await.ok().unwrap();
        assert_eq!(report.targets(), 1);
        // The target is offered either way; what cannot be carried is disclosed.
        assert!(report.complete(), "{case}");
        assert_eq!(report.lossless(), lossless, "{case}");
        assert_eq!(calls.get(), 0, "authoring must not dispatch");
        let draft = &report.document;
        let input = draft.operations().remove(0).input().unwrap().json();
        let member: serde_json_compat::Value =
            serde_json_compat::from_str(&input.at("/properties/limit").unwrap().text()).unwrap();
        if carried {
            // A `$schema` is never written: the document's schemas are 2020-12 already.
            assert_eq!(
                member,
                serde_json_compat::json!({"type": "string", "$ref": "#/schemas/Count"}),
                "{case}"
            );
            let count: serde_json_compat::Value =
                serde_json_compat::from_str(&draft.schema("Count").unwrap().json().text()).unwrap();
            let expected = if lossless {
                serde_json_compat::json!({"type": "integer"})
            } else {
                serde_json_compat::json!({})
            };
            assert_eq!(count, expected, "{case}");
        } else {
            // A schema of another dialect is never read as 2020-12.
            assert_eq!(member, serde_json_compat::json!({}), "{case}");
        }
        // No schema of the description is evaluated on the request side, so the pulled
        // binding sends each value as its own JSON type writes it.
        let binding = draft.bindings().unwrap().remove(0).key().to_owned();
        for (input, target) in [
            (
                r#"{"limit":5}"#,
                "https://version.example.invalid/ping?limit=5",
            ),
            (
                r#"{"limit":"abc"}"#,
                "https://version.example.invalid/ping?limit=abc",
            ),
        ] {
            let request = openbindings_invocation::BindingRequest::new(draft.clone(), &binding);
            sdk::values(&provider, request, &[input]).await.unwrap();
            assert_eq!(targets.borrow().last().unwrap(), target);
        }
        assert_eq!(calls.get(), 2);
    }
}

#[tokio::test]
async fn each_editions_schema_is_written_with_its_own_meaning() {
    for (kind, version, schema, written) in [
        (
            KIND_30,
            "3.0.4",
            r#"{"type":"string"}"#,
            r#"{"type":"string"}"#,
        ),
        // `nullable: false` is the default; `true` admits null, and only beside `type`.
        (
            KIND_30,
            "3.0.4",
            r#"{"type":"string","nullable":false}"#,
            r#"{"type":"string"}"#,
        ),
        (
            KIND_30,
            "3.0.4",
            r#"{"type":"string","nullable":true}"#,
            r#"{"type":["string","null"]}"#,
        ),
        (KIND_30, "3.0.4", r#"{"nullable":true}"#, "{}"),
        // A 3.0 Reference Object's siblings are ignored; a 3.1 reference's apply.
        (
            KIND_30,
            "3.0.4",
            r##"{"$ref":"#/components/schemas/Text","type":"integer"}"##,
            r##"{"$ref":"#/schemas/Text"}"##,
        ),
        (
            KIND_31,
            "3.1.2",
            r##"{"$ref":"#/components/schemas/Text","type":"string"}"##,
            r##"{"$ref":"#/schemas/Text","type":"string"}"##,
        ),
        (
            KIND_31,
            "3.1.2",
            r#"{"type":["string","null"]}"#,
            r#"{"type":["string","null"]}"#,
        ),
        (KIND_31, "3.1.2", "true", "true"),
    ] {
        let mut api: serde_json_compat::Value = serde_json_compat::from_str(SIMPLE).unwrap();
        api["openapi"] = version.into();
        api["components"] = serde_json_compat::json!({"schemas":{"Text":{"type":"string"}}});
        api["paths"]["/ping"]["get"]["parameters"] = serde_json_compat::json!([{"name":"q","in":"query","schema":serde_json_compat::from_str::<serde_json_compat::Value>(schema).unwrap()}]);
        let src = source(kind, &api.to_string());
        let count = Rc::new(Cell::new(0));
        let provider = OpenApi::default().with_transport(transport(
            count.clone(),
            Default::default(),
            204,
            "",
            BodyState::Complete,
        ));
        let generated = synth(&provider, &src).await.ok().unwrap();
        assert_eq!(generated.targets(), 1);
        assert!(generated.lossless(), "{kind} {schema}");
        assert_eq!(count.get(), 0);
        let input = generated
            .document
            .operations()
            .remove(0)
            .input()
            .unwrap()
            .json();
        let member: serde_json_compat::Value =
            serde_json_compat::from_str(&input.at("/properties/q").unwrap().text()).unwrap();
        assert_eq!(
            member,
            serde_json_compat::from_str::<serde_json_compat::Value>(written).unwrap(),
            "{kind} {schema}"
        );
    }
    // Protocol Reference Objects are resolved by the client. Conflicting siblings
    // on 3.0 parameter/requestBody/response references are ignored upstream.
    let api = r##"{"openapi":"3.0.4","info":{"title":"References","version":"1"},"servers":[{"url":"https://version.example.invalid"}],"paths":{"/ping":{"post":{"parameters":[{"$ref":"#/components/parameters/Q","name":"wrong","in":"header","schema":{"type":"array"}}],"requestBody":{"$ref":"#/components/requestBodies/Body","content":{"text/plain":{}}},"responses":{"200":{"$ref":"#/components/responses/Reply","content":{"text/plain":{}}}}}}},"components":{"parameters":{"Q":{"name":"q","in":"query","schema":{"type":"string"}}},"requestBodies":{"Body":{"content":{"application/json":{"schema":{"type":"object","nullable":true}}}}},"responses":{"Reply":{"description":"JSON","content":{"application/json":{"schema":{"type":"object","nullable":true}}}}}}}"##;
    let src = source(KIND_30, api);
    let count = Rc::new(Cell::new(0));
    let provider = OpenApi::default().with_transport(transport(
        count.clone(),
        Default::default(),
        200,
        "null",
        BodyState::Complete,
    ));
    let report = synth(&provider, &src).await.ok().unwrap();
    assert!(report.complete());
    assert!(report.lossless());
    let op = report.document.operations().remove(0);
    // The referenced Response Object's JSON schema is the output, written as 2020-12; its
    // sibling `content` is ignored, and so is the Request Body Object's.
    let schema = |slot: Option<openbindings::Schema>, pointer: &str| -> serde_json_compat::Value {
        let slot = slot.unwrap().json();
        serde_json_compat::from_str(&slot.at(pointer).unwrap().text()).unwrap()
    };
    let nullable = serde_json_compat::json!({"type": ["object", "null"]});
    assert_eq!(schema(op.output(), ""), nullable);
    assert_eq!(schema(op.input(), "/properties/payload"), nullable);
    assert_eq!(
        schema(op.input(), "/properties/q"),
        serde_json_compat::json!({"type": "string"})
    );
    assert_eq!(
        invoke(
            &provider,
            &src,
            "/ping",
            "post",
            &[r#"{"query":{"q":"x"},"body":null}"#],
            None
        )
        .await
        .unwrap()[0]
            .text(),
        "null"
    );
    assert_eq!(count.get(), 1);
}
/// A native request as the natural input a binding's member map places there: each slot's
/// member holds the native value at that slot, exactly as written. Without a member map it
/// is unchanged.
fn natural(native: &str, binding: &openbindings::Binding) -> String {
    let data = binding.data().unwrap();
    let Some(map) = data.get("input") else {
        return native.to_owned();
    };
    let native = JsonValue::parse(native).unwrap();
    let mut members = Vec::new();
    for slot in map.members().unwrap() {
        let location = slot.name.as_str().unwrap();
        let Some(value) = native.get(&location) else {
            continue;
        };
        match slot.value.as_str() {
            Some(member) => members.push((member.into_owned(), value.text().into_owned())),
            None => {
                for parameter in slot.value.members().unwrap() {
                    let name = parameter.name.as_str().unwrap();
                    if let (Some(member), Some(value)) =
                        (parameter.value.as_str(), value.get(&name))
                    {
                        members.push((member.into_owned(), value.text().into_owned()));
                    }
                }
            }
        }
    }
    let members: Vec<_> = members
        .iter()
        .map(|(name, value)| format!("{}:{value}", serde_json_compat::json!(name)))
        .collect();
    format!("{{{}}}", members.join(","))
}
fn resources() -> Options {
    use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
    use openbindings_openapi::ResourceLayout;
    let mut options = Options::default();
    options.resources = vec![
        ResourceInput::at(
            "https://descriptions.example.invalid/archive/pieces/routes.json",
            include_bytes!("fixtures/v30/routes.json").as_slice(),
        )
        .unwrap()
        .layout(ResourceLayout::new().protocol(
            "/Lookup",
            ReferenceKind::PathItem,
            Edition::OpenApi30,
        )),
        ResourceInput::at(
            "https://descriptions.example.invalid/archive/pieces/parameters.json",
            include_bytes!("fixtures/v30/parameters.json").as_slice(),
        )
        .unwrap()
        .layout(ResourceLayout::new().protocol(
            "/Key",
            ReferenceKind::Parameter,
            Edition::OpenApi30,
        )),
    ];
    options
}
#[tokio::test]
async fn independent_manual_and_synthesized_reloaded_consumers_use_real_http() {
    use std::{
        io::{Read, Write},
        time::{Duration, Instant},
    };
    let exchanges: Vec<serde_json_compat::Value> =
        serde_json_compat::from_str(include_str!("fixtures/v30/exchanges.json")).unwrap();
    let listener = listener::bind();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let oracle = exchanges.clone();
    let wire = std::thread::spawn(move || {
        for row in oracle.iter().cycle().take(oracle.len() * 2) {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing HTTP exchange");
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                socket.read_exact(&mut b).unwrap();
                head.push(b[0]);
                assert!(head.len() < 65536);
            }
            let head = String::from_utf8(head).unwrap();
            assert_eq!(
                head.lines().next().unwrap(),
                format!(
                    "{} {} HTTP/1.1",
                    row["method"].as_str().unwrap(),
                    row["target"].as_str().unwrap()
                )
            );
            let length = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|s| s.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut body = vec![0; length];
            socket.read_exact(&mut body).unwrap();
            assert_eq!(
                body,
                row["request"].as_str().unwrap_or("").as_bytes(),
                "literal request entity bytes"
            );
            let status = row["status"].as_u64().unwrap();
            let response = row["response"].as_str().unwrap();
            let media = if status == 404 {
                "text/plain"
            } else {
                "application/json"
            };
            write!(socket,"HTTP/1.1 {status} Fixture\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
        }
    });
    let manual = include_str!("fixtures/v30/manual.obi.json")
        .replace("https://archive.example.invalid", &origin);
    let saved = {
        let original = Document::parse(&manual).unwrap().validate().unwrap();
        let original = original.conformant().unwrap();
        let entry = original.source("archive").unwrap();
        let count = Rc::new(Cell::new(0));
        let provider = OpenApi::new(resources()).unwrap().with_transport(transport(
            count.clone(),
            Default::default(),
            200,
            "null",
            BodyState::Complete,
        ));
        let generated =
            sdk::pull_document(&provider, sdk::only_source(&manual, "archive"), "archive")
                .await
                .ok()
                .unwrap();
        assert_eq!(generated.targets(), 2);
        assert!(generated.complete());
        // Every schema the description declares is carried, 3.0's `nullable` included.
        assert!(generated.lossless());
        assert_eq!(count.get(), 0);
        // The pull adds to the document and leaves its source entry exactly as it was.
        let new = generated.document.source("archive").unwrap();
        assert_eq!(new.value().text(), entry.value().text());
        assert_eq!(new.kind(), KIND_30);
        assert_eq!(
            new.value().get("x-owner").unwrap().text(),
            entry.value().get("x-owner").unwrap().text()
        );
        generated.text()
    };
    for text in [&manual, &saved] {
        let document = Document::parse(text).unwrap();
        let draft = &document;
        let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
        let provider = OpenApi::new(resources()).unwrap().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let client = client.clone();
                async move {
                    dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel)
                        .await
                }
            },
        );
        let interface = draft
            .clone()
            .validate()
            .unwrap()
            .conformant()
            .expect("conformant invocation document");
        let invoker = sdk::operations(provider);
        for row in &exchanges {
            let method = row["method"].as_str().unwrap().to_ascii_lowercase();
            let binding = interface
                .bindings()
                .unwrap()
                .into_iter()
                .find(|b| {
                    b.data().unwrap().get("method").unwrap().as_str().as_deref()
                        == Some(method.as_str())
                })
                .unwrap();
            let name = binding.operation_key();
            // The manual bindings take the native request; the pulled ones take natural
            // input, which their member maps place.
            let input = natural(row["input"].as_str().unwrap(), &binding);
            let request = OperationRequest::operation(interface.clone(), name);
            let (values, outcome) = sdk::operate(&invoker, request, &[&input]).await;
            if let Some(error) = row.get("error") {
                let error_actual = outcome.unwrap_err();
                assert_eq!(error_actual.code(), error.as_str().unwrap());
                assert!(error_actual.data().is_none());
                assert!(values.is_empty());
            } else {
                let expected: Vec<&str> = row["output"].as_str().into_iter().collect();
                assert_eq!(values, expected);
                assert!(outcome.is_ok());
            }
        }
    }
    wire.join().unwrap();
    let draft = sdk::conformant(&saved);
    let entry = draft.source("archive").unwrap();
    let src = &Source {
        kind: entry.kind().into_owned(),
        data: entry.data().unwrap().text().into_owned(),
    };
    let count = Rc::new(Cell::new(0));
    let missing = OpenApi::default().with_transport(transport(
        count.clone(),
        Default::default(),
        200,
        "null",
        BodyState::Complete,
    ));
    assert!(!synth(&missing, src).await.ok().unwrap().exhaustive());
    assert!(
        invoke(
            &missing,
            src,
            "/records/{key}",
            "get",
            &[r#"{"path":{"key":"a-7"}}"#],
            None
        )
        .await
        .is_err()
    );
    assert_eq!(count.get(), 0);
}
#[tokio::test]
async fn contexts_statuses_and_finite_boundaries_hold_for_each_kind() {
    use openbindings_openapi::{CODE_RESPONSE, CODE_STATUS};
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let src=source(kind,&SIMPLE.replace("3.0.4",version).replace(r#"{"url":"https://version.example.invalid"}"#,r#"{"url":"https://version.example.invalid"},{"url":"https://second.example.invalid"}"#));
        let count = Rc::new(Cell::new(0));
        let targets = Rc::new(RefCell::new(vec![]));
        let provider = OpenApi::default().with_transport(transport(
            count.clone(),
            targets.clone(),
            404,
            "not json",
            BodyState::Complete,
        ));
        // No choice, and a `url` naming no declared server, both ask for the server.
        for context in [
            json("{}"),
            json(
                &serde_json_compat::json!({"server":{"url":"https://unlisted.example.invalid"}})
                    .to_string(),
            ),
        ] {
            let error = invoke(&provider, &src, "/ping", "get", &["{}"], Some(&context))
                .await
                .unwrap_err();
            assert_eq!(error.code(), "CONTEXT_REQUIRED");
            let challenge = error.data().unwrap().text();
            assert!(challenge.contains("\"server\""));
            assert!(!challenge.contains(kind));
            assert!(!challenge.contains("unlisted"));
            assert_eq!(count.get(), 0);
        }
        let context = json(
            &serde_json_compat::json!({"server":{"url":"https://second.example.invalid"}})
                .to_string(),
        );
        // This host answers 404, which no `failure` maps.
        let error = invoke(&provider, &src, "/ping", "get", &["{}"], Some(&context))
            .await
            .unwrap_err();
        assert_eq!(error.code(), CODE_STATUS);
        assert!(error.data().is_none());
        assert_eq!(&*targets.borrow(), &["https://second.example.invalid/ping"]);
        assert_eq!(
            invoke(&provider, &src, "/ping", "get", &["{}"], None)
                .await
                .unwrap_err()
                .code(),
            "CONTEXT_REQUIRED"
        );
        assert_eq!(count.get(), 1);
        let src = source(kind, &SIMPLE.replace("3.0.4", version));
        for inputs in [vec!["{}", "{}"], vec![r#"{"body":null,"body":null}"#]] {
            assert_eq!(
                invoke(&provider, &src, "/ping", "get", &inputs, None)
                    .await
                    .unwrap_err()
                    .code(),
                "ERR_REFUSED"
            );
            assert_eq!(count.get(), 1);
        }
        // No value makes the one request too; this host answers it with a 404.
        assert_eq!(
            invoke(&provider, &src, "/ping", "get", &[], None)
                .await
                .unwrap_err()
                .code(),
            CODE_STATUS
        );
        assert_eq!(count.get(), 2);
        let bytes = src.data.len();
        for (limit, ok) in [(bytes, true), (bytes - 1, false)] {
            let mut options = Options::default();
            options.source_bytes = limit;
            assert_eq!(
                synth(OpenApi::new(options).unwrap(), &src).await.is_ok(),
                ok
            );
        }
        let mut options = Options::default();
        options.result_bytes = 1;
        assert!(synth(OpenApi::new(options).unwrap(), &src).await.is_err());
        let mut api: serde_json_compat::Value =
            serde_json_compat::from_str(&SIMPLE.replace("3.0.4", version)).unwrap();
        let mut op = api["paths"]["/ping"]["get"].clone();
        op["requestBody"] =
            serde_json_compat::json!({"required":true,"content":{"application/json":{}}});
        api["paths"]["/ping"] = serde_json_compat::json!({"post":op});
        let src = source(kind, &api.to_string());
        for (limit, ok) in [(4, true), (3, false)] {
            let mut options = Options::default();
            options.limits.body_bytes = limit;
            let calls = Rc::new(Cell::new(0));
            let p = OpenApi::new(options).unwrap().with_transport(transport(
                calls.clone(),
                Default::default(),
                204,
                "",
                BodyState::Complete,
            ));
            assert_eq!(
                invoke(&p, &src, "/ping", "post", &[r#"{"body":null}"#], None)
                    .await
                    .is_ok(),
                ok
            );
            assert_eq!(calls.get(), usize::from(ok));
            let before = calls.get();
            assert!(
                invoke(&p, &src, "/ping", "post", &["{}"], None)
                    .await
                    .is_err()
            );
            assert_eq!(calls.get(), before);
        }
        // Malformed JSON is an answer that cannot become a value; a truncated body is no
        // complete answer at all.
        for (body, state, code) in [
            ("{", BodyState::Complete, CODE_RESPONSE),
            ("null", BodyState::Truncated, "ERR_EXECUTION_FAILED"),
        ] {
            let p = OpenApi::default().with_transport(transport(
                Default::default(),
                Default::default(),
                200,
                body,
                state,
            ));
            assert_eq!(
                invoke(&p, &src, "/ping", "post", &[r#"{"body":null}"#], None)
                    .await
                    .unwrap_err()
                    .code(),
                code
            );
        }
    }
}

#[tokio::test]
async fn get_request_body_uses_the_source_edition_semantics() {
    for (kind, version, has_body) in [(KIND_30, "3.0.4", false), (KIND_31, "3.1.2", true)] {
        let mut api: serde_json_compat::Value = serde_json_compat::from_str(SIMPLE).unwrap();
        api["openapi"] = version.into();
        api["paths"]["/ping"]["get"]["requestBody"] =
            serde_json_compat::json!({"required":true,"content":{"application/json":{}}});
        let src = source(kind, &api.to_string());
        let count = Rc::new(Cell::new(0));
        let sent = count.clone();
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let sent = sent.clone();
                async move {
                    request
                        .invoke(
                            cancel,
                            &HostCapabilities::programmable(),
                            move |wire, _| async move {
                                // Both invoke paths below check literal body bytes via the prepared wire request.
                                sent.set(sent.get() + 1);
                                assert_eq!(
                                    wire.body().map(AsRef::as_ref),
                                    if has_body {
                                        Some(b"null".as_slice())
                                    } else {
                                        None
                                    }
                                );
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
                }
            },
        );
        let result = synth(&provider, &src).await.ok().unwrap();
        assert!(result.complete());
        let input = result
            .document
            .operations()
            .remove(0)
            .input()
            .unwrap()
            .json();
        assert_eq!(
            input.get("properties").unwrap().get("payload").is_some(),
            has_body
        );
        let accepted = if has_body { r#"{"body":null}"# } else { "{}" };
        let rejected = if has_body { "{}" } else { r#"{"body":null}"# };
        assert!(
            invoke(&provider, &src, "/ping", "get", &[accepted], None)
                .await
                .is_ok()
        );
        assert_eq!(
            invoke(&provider, &src, "/ping", "get", &[rejected], None)
                .await
                .unwrap_err()
                .code(),
            "ERR_REFUSED"
        );
        assert_eq!(count.get(), 1);
    }
}

/// OAS 3.0.4 makes consumers ignore the request body of an OPTIONS target, as of GET, HEAD
/// and DELETE (OA30-013), and requires an Operation Object's `responses` (OA30-009). Under
/// the 3.1 kind both are ordinary: OPTIONS content is sent and `responses` is optional.
#[tokio::test]
async fn the_30_edition_ignores_options_bodies_and_requires_responses() {
    let sent = Rc::new(Cell::new(0));
    let targets = Rc::new(RefCell::new(Vec::new()));
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let thirty = kind == KIND_30;
        let mut api: serde_json_compat::Value = serde_json_compat::from_str(SIMPLE).unwrap();
        api["openapi"] = version.into();
        api["paths"]["/ping"]["options"] = serde_json_compat::json!({
            "requestBody": {"content": {"application/json": {}}},
            "responses": {"204": {"description": "No entity"}}
        });
        api["paths"]["/bare"] = serde_json_compat::json!({"get": {"operationId": "bare"}});
        let src = source(kind, &api.to_string());
        let provider = OpenApi::default().with_transport(transport(
            sent.clone(),
            targets.clone(),
            204,
            "",
            BodyState::Complete,
        ));
        let before = sent.get();
        // A body for an OPTIONS target, as a native member or through a body slot.
        let body = invoke(
            &provider,
            &src,
            "/ping",
            "options",
            &[r#"{"body":{"x":1}}"#],
            None,
        )
        .await;
        assert_eq!(body.is_err(), thirty, "{kind}: {body:?}");
        let binding =
            serde_json_compat::json!({"path":"/ping","method":"options","input":{"body":"*"}})
                .to_string();
        let request = BindingRequest::new(
            sdk::document(&src.kind, Some(&src.data), Some(&binding)),
            sdk::BINDING,
        );
        let slot = sdk::drive(&provider, request, &[r#"{"x":1}"#]).await.1;
        assert_eq!(slot.is_err(), thirty, "{kind}: {slot:?}");
        // Without content the OPTIONS request goes under either kind.
        assert!(
            invoke(&provider, &src, "/ping", "options", &["{}"], None)
                .await
                .is_ok()
        );
        // An operation without `responses` is unusable under the 3.0 kind only.
        let bare = invoke(&provider, &src, "/bare", "get", &[], None).await;
        assert_eq!(bare.is_err(), thirty, "{kind}: {bare:?}");
        if thirty {
            assert_eq!(body.unwrap_err().code(), "ERR_REFUSED");
            assert_eq!(slot.unwrap_err().code(), "ERR_REFUSED");
            assert_eq!(bare.unwrap_err().code(), "ERR_REFUSED");
            // Only the OPTIONS request without content was sent.
            assert_eq!(sent.get() - before, 1, "{kind}");
        } else {
            assert_eq!(sent.get() - before, 4, "{kind}");
        }
    }
}
