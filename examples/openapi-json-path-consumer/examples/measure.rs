//! CPU comparison: no socket latency, no advertised HTTP-parity claim.
use dynamic_openapi_client as client;
use openapi_json_path_consumer::{Source, conformant, finite, reply, source};
use openbindings::{ConformantDocument, Document, Edit, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_invocation::{
    BindingChoice, BindingInvoker, BindingInvokerExt, BindingRequest, CancellationToken,
    ContextChallenge, DefaultOperationInvoker, InvocationError, OperationRequest, ProviderIo,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::OpenApi;
use openbindings_source_pull::{PullRequest, SourcePullerExt};
use std::{
    collections::BTreeMap,
    future::Future,
    hint::black_box,
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};
fn ready<F: Future>(future: F) -> F::Output {
    let mut f = std::pin::pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..1000 {
        if let Poll::Ready(value) = f.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("benchmark host unexpectedly pending")
}
fn sample(mut f: impl FnMut()) -> Vec<f64> {
    f();
    (0..7)
        .map(|_| {
            let start = Instant::now();
            let mut n = 0u64;
            while start.elapsed() < Duration::from_millis(50) {
                f();
                n += 1;
            }
            start.elapsed().as_nanos() as f64 / n as f64
        })
        .collect()
}
fn description(n: usize, method: &str, version: &str) -> String {
    let paths:BTreeMap<_,_>=(0..n).map(|i|(format!("/p{i}"),serde_json::json!({method:{"requestBody":if method=="post" {serde_json::json!({"content":{"application/json":{}}})}else{serde_json::Value::Null},"responses":{"200":{"description":"json","content":{"application/json":{}}}}}}))).collect();
    let mut v = serde_json::json!({"openapi":version,"info":{"title":"Measure","version":"1"},"servers":[{"url":"https://measure.invalid"}],"paths":paths});
    if method == "get" {
        for value in v["paths"].as_object_mut().unwrap().values_mut() {
            value["get"].as_object_mut().unwrap().remove("requestBody");
        }
    }
    v.to_string()
}
fn client_doc(text: &str) -> client::Document {
    client::Document::parse(text.as_bytes(), None, client::Limits::default()).unwrap()
}
fn schema() -> JsonValue {
    JsonValue::parse(r#"{"additionalProperties":false,"properties":{"path":{"additionalProperties":false,"properties":{},"required":[],"type":"object"},"query":{"additionalProperties":false,"properties":{},"required":[],"type":"object"}},"required":[],"type":"object"}"#).unwrap()
}
/// The document a pull of `source` into `source.alone("api")` gives, authored directly
/// from the client's inventory.
fn authored(source: &Source, document: &client::Document) -> ConformantDocument {
    let mut operations = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let schema = schema();
    for op in document.operations() {
        // Generated paths are `/p{i}` without operationId; the pull derives `get_p{i}`.
        let key = format!("get_{}", op.path().trim_start_matches('/'));
        operations.insert(
            key.clone(),
            JsonValue::from_serializable(&BTreeMap::from([("input", schema.clone())])).unwrap(),
        );
        let binding = serde_json::json!({"operation":key,"source":"api","data":{"path":op.path(),"method":"get"}});
        bindings.insert(key, JsonValue::parse(binding.to_string()).unwrap());
    }
    // One parse, one edit and one validation, as a document built from scratch takes.
    let document = Document::parse(format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"api":{}}}}}"#,
        source.entry().text()
    ))
    .unwrap();
    document
        .edit(&[
            Edit::set(
                &["operations"],
                JsonValue::from_serializable(&operations).unwrap(),
            ),
            Edit::set(
                &["bindings"],
                JsonValue::from_serializable(&bindings).unwrap(),
            ),
        ])
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .unwrap()
}
/// A provider that echoes one fixed value once input closes.
struct Echo(JsonValue);
impl BindingInvoker for Echo {
    type Invoke<'a> = std::pin::Pin<Box<dyn Future<Output = Result<(), InvocationError>> + 'a>>;
    type Preflight<'a> = std::future::Ready<Result<Option<ContextChallenge>, InvocationError>>;
    fn handle_invoke<'a>(
        &'a self,
        _: BindingRequest,
        io: ProviderIo,
        _: CancellationToken,
    ) -> Self::Invoke<'a> {
        Box::pin(async move {
            let (mut input, mut output) = io.split();
            while input.next().await.is_some() {}
            output.send(self.0.clone()).await
        })
    }
    fn handle_preflight<'a>(
        &'a self,
        _: BindingRequest,
        _: CancellationToken,
    ) -> Self::Preflight<'a> {
        std::future::ready(Ok(None))
    }
}
/// One finite call over `invoke`; its one value, or none.
fn once<F: Future<Output = Result<(), InvocationError>>>(
    call: openbindings_invocation::Invocation<F>,
    value: &JsonValue,
) -> Option<JsonValue> {
    ready(finite(call, value.clone())).unwrap()
}
fn main() {
    let mode = std::env::args().nth(1).unwrap();
    let version = std::env::args().nth(2).unwrap_or_else(|| "3.1.2".into());
    let kind = match version.as_str() {
        "3.0.4" => openbindings_openapi::KIND_30,
        "3.1.2" => openbindings_openapi::KIND_31,
        _ => panic!("unsupported benchmark version"),
    };
    let candidate = mode == "candidate";
    let mut rows = Vec::new();
    for n in [1, 32, 512] {
        let text = description(n, "get", &version);
        let src = source(kind, &text);
        for stage in ["source-generation", "client-source-preparation"] {
            let samples = sample(|| {
                if stage == "source-generation" {
                    black_box(description(n, "get", &version));
                } else {
                    black_box(client_doc(&text));
                }
            });
            rows.push(
                serde_json::json!({"workload":"stage","stage":stage,"n":n,"samples_ns":samples}),
            );
        }
        let document = client_doc(&text);
        let provider = OpenApi::default();
        let req = PullRequest::new(src.alone("api"), "api");
        let pull = |provider: &OpenApi| {
            ready(provider.pull_source(req.clone(), CancellationToken::new()))
                .ok()
                .unwrap()
                .into_pulled()
                .unwrap()
        };
        let (_, initial) = pull(&provider);
        assert_eq!(initial.operations().len(), n);
        // Baseline and candidate contain the same source and operation schemas.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(authored(&src, &document).value().text())
                .unwrap(),
            serde_json::from_str::<serde_json::Value>(initial.value().text()).unwrap()
        );
        for cold in [false, true] {
            let samples = sample(|| {
                if candidate {
                    if cold {
                        black_box(pull(&OpenApi::default()));
                    } else {
                        black_box(pull(&provider));
                    }
                } else if cold {
                    black_box(authored(&src, &client_doc(&text)));
                } else {
                    black_box(authored(&src, &document));
                }
            });
            rows.push(
                serde_json::json!({"workload":"pull","n":n,"cold":cold,"samples_ns":samples}),
            );
        }
    }
    for method in ["get", "post"] {
        for bytes in [1024, 65536] {
            let text = description(1, method, &version);
            let src = source(kind, &text);
            let document = client_doc(&text);
            let op = document.operations().next().unwrap();
            let body = format!("\"{}\"", "x".repeat(bytes - 2));
            let native_request = if method == "post" {
                format!("{{\"body\":{body}}}")
            } else {
                "{}".into()
            };
            let value = JsonValue::parse(&native_request).unwrap();
            let input_body = (method == "post")
                .then(|| client::exact::Value::parse(&body, client::Limits::default()).unwrap());
            let prepare = |operation: &client::Operation| {
                let mut request = operation.request();
                if let Some(body) = &input_body {
                    request = request.json_exact(body);
                }
                request.prepare().unwrap()
            };
            let response = body.clone();
            let host = move |request: client::transport::PreparedRequest,
                             cancel: client::Cancellation| {
                let response = response.clone();
                async move {
                    request
                        .invoke(
                            cancel,
                            &client::transport::HostCapabilities::programmable(),
                            move |_, _| async move { reply(&response) },
                        )
                        .await
                }
            };
            let prepared = prepare(&op);
            let exact_response =
                client::exact::Value::parse(&body, client::Limits::default()).unwrap();
            let retained = JsonValue::parse(&body).unwrap();
            for stage in [
                "request-preparation",
                "dispatch-and-client-decode",
                "input-bridge",
                "output-bridge",
                "retained-output-clone",
            ] {
                let samples = sample(|| match stage {
                    "request-preparation" => {
                        black_box(prepare(&op));
                    }
                    "dispatch-and-client-decode" => {
                        black_box(
                            ready(host(prepared.clone(), client::Cancellation::default()))
                                .received_2xx_json_exact()
                                .unwrap(),
                        );
                    }
                    "input-bridge" => {
                        if let Some(body) = value.get("body") {
                            black_box(
                                client::exact::Value::parse(body.text(), client::Limits::default())
                                    .unwrap(),
                            );
                        } else {
                            black_box(&value);
                        }
                    }
                    "output-bridge" => {
                        black_box(JsonValue::parse(exact_response.source()).unwrap());
                    }
                    _ => {
                        black_box(retained.clone());
                    }
                });
                rows.push(serde_json::json!({"workload":"stage","stage":stage,"method":method,"bytes":bytes,"samples_ns":samples}));
            }
            let provider = OpenApi::default().with_transport(host.clone());
            let binding =
                JsonValue::parse(serde_json::json!({"path":"/p0","method":method}).to_string())
                    .unwrap();
            let request = src.request(&binding);
            let echo = Echo(retained.clone());
            let samples = sample(|| {
                let job = echo
                    .invoke(request.clone(), CancellationToken::new())
                    .unwrap();
                black_box(once(job, &value).unwrap());
            });
            rows.push(serde_json::json!({"workload":"stage","stage":"checked-binding-lifecycle","method":method,"bytes":bytes,"samples_ns":samples}));
            let interface = request.interface.clone();
            let operations = DefaultOperationInvoker::new(
                &provider,
                DefaultEvaluator::new(),
                ExternalSchemas::default(),
            );
            for layer in ["binding", "operation"] {
                let samples = sample(|| {
                    if candidate {
                        let out = if layer == "binding" {
                            let job = provider
                                .invoke(request.clone(), CancellationToken::new())
                                .unwrap();
                            once(job, &value).unwrap()
                        } else {
                            let request = OperationRequest::operation(interface.clone(), "call");
                            let job = operations
                                .invoke(request, CancellationToken::new())
                                .unwrap();
                            once(job, &value).unwrap()
                        };
                        assert_eq!(out.text().len(), bytes);
                        black_box(out);
                    } else {
                        let prepared = prepare(&op);
                        let outcome = ready(host(prepared, client::Cancellation::default()));
                        let output = outcome.received_2xx_json_exact().unwrap();
                        assert_eq!(output.source().len(), bytes);
                        black_box(output);
                    }
                });
                rows.push(serde_json::json!({"workload":"invocation","method":method,"bytes":bytes,"payload":native_request.len()+bytes,"layer":layer,"cold":false,"samples_ns":samples}));
            }
            let samples = sample(|| {
                if candidate {
                    let provider = OpenApi::default().with_transport(host.clone());
                    let job = provider
                        .invoke(request.clone(), CancellationToken::new())
                        .unwrap();
                    black_box(once(job, &value));
                } else {
                    let d = client_doc(&text);
                    let op = d.operations().next().unwrap();
                    let prepared = prepare(&op);
                    black_box(
                        ready(host(prepared, client::Cancellation::default()))
                            .received_2xx_json_exact()
                            .unwrap(),
                    );
                }
            });
            rows.push(serde_json::json!({"workload":"cold-setup-and-invocation","method":method,"bytes":bytes,"source_bytes":text.len(),"samples_ns":samples}));
            // Separate matched contract overhead, not attributed to protocol adaptation.
            let doc = conformant(
                Document::parse(interface.value().text())
                    .unwrap()
                    .edit(&[Edit::set(
                        &["operations", "call", "input"],
                        JsonValue::parse(r#"{"type":"object"}"#).unwrap(),
                    )])
                    .unwrap()
                    .value()
                    .text(),
            );
            let call = doc
                .operation_identified_by("call")
                .expect("declared operation");
            let contract = call
                .input()
                .expect("declared input")
                .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
                .unwrap();
            // Retain compiled contracts for the warm workload; each attempt consumes a clone.
            let prepared_operation = operations
                .prepare(doc, "call", &CancellationToken::new())
                .ok()
                .unwrap();
            let samples = sample(|| {
                if candidate {
                    let job = prepared_operation
                        .clone()
                        .invoke(
                            &provider,
                            BindingChoice::Sole,
                            None,
                            CancellationToken::new(),
                        )
                        .unwrap();
                    black_box(once(job, &value));
                } else {
                    assert!(matches!(contract.evaluate(&value), ValueOutcome::Satisfies));
                    let prepared = prepare(&op);
                    black_box(
                        ready(host(prepared, client::Cancellation::default()))
                            .received_2xx_json_exact()
                            .unwrap(),
                    );
                }
            });
            rows.push(serde_json::json!({"workload":"conformant-invocation","method":method,"bytes":bytes,"payload":native_request.len()+bytes,"samples_ns":samples}));
        }
    }
    println!(
        "{}",
        serde_json::json!({"mode":mode,"edition":version,"rows":rows})
    );
}
