//! Swagger 2.0 invocation of a Kubernetes description, in three stages kept apart.
//! Discovery is what a pull reports for each target; projection is the operation and
//! binding data it offers; dispatch is a real `OpenApi` provider driving a recording
//! transport, so what would reach the wire is observed and nothing leaves the process.
//! A PATCH whose `consumes` names several patch algorithms is sent only under an explicit
//! `media`, as written, and is refused before any request without one; a GET is sent
//! through its pulled binding and its output read. Neither is sent before the caller
//! chooses an origin and supplies its credential. The GET and the PATCH are separate
//! tests, so one failing leaves the other's evidence. The synthetic counterpart runs as
//! ordinary tests; the unmodified publisher original runs, ignored, from the file at `KUBE`.
//! Every failure names its stage, the refusal's code, class, remedy and reason, and what
//! was sent, with the credential redacted.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{BindingRequest, InvocationError};
use openbindings_openapi::{KIND_20, OpenApi, Preflight};
use serde_json_compat::{Value, json};
use std::{pin::Pin, sync::Arc};
use wire::{Seen, Wire};

const PATH: &str = "/api/v1/namespaces/{namespace}/configmaps/{name}";
const RESOURCE: &str = "/api/v1/namespaces/test/configmaps/local";
const JSON_PATCH: &str = "application/json-patch+json";
const MERGE: &str = "application/merge-patch+json";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
const APPLY: &str = "application/apply-patch+yaml";
/// The caller's own origin: the descriptions name no host.
const BASE: &str = "https://cluster.example.test";
const TOKEN: &str = "Bearer placeholder";
/// The secret part of `TOKEN`, which no diagnostic shows.
const SECRET: &str = "placeholder";
const PAYLOAD: &str = r#"{"data":{"k":null}}"#;
const CONFIG_MAP: &str = r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"local","namespace":"test"},"data":{"k":"v"}}"#;

/// The shape of the published description around one ConfigMap: no host, a bearer token
/// in `authorization`, path-level parameters, and a PATCH consuming four algorithms.
fn synthetic() -> Value {
    let config_map = json!({"$ref": "#/definitions/io.k8s.api.core.v1.ConfigMap"});
    let produces = json!([
        "application/json",
        "application/yaml",
        "application/vnd.kubernetes.protobuf"
    ]);
    let gvk = json!({"group": "", "kind": "ConfigMap", "version": "v1"});
    json!({
        "swagger": "2.0",
        "info": {"title": "Kubernetes", "version": "unversioned"},
        "securityDefinitions": {
            "BearerToken": {"type": "apiKey", "name": "authorization", "in": "header"}
        },
        "security": [{"BearerToken": []}],
        "definitions": {
            "io.k8s.api.core.v1.ConfigMap": {"type": "object", "properties": {
                "apiVersion": {"type": "string"},
                "kind": {"type": "string"},
                "data": {"type": "object", "additionalProperties": {"type": "string"}},
                "metadata": {"type": "object"}
            }},
            "io.k8s.apimachinery.pkg.apis.meta.v1.Patch": {"type": "object"}
        },
        "paths": {PATH: {
            "get": {
                "operationId": "readCoreV1NamespacedConfigMap",
                "consumes": ["*/*"],
                "produces": produces,
                "responses": {
                    "200": {"description": "OK", "schema": config_map},
                    "401": {"description": "Unauthorized"}
                },
                "x-kubernetes-action": "get",
                "x-kubernetes-group-version-kind": gvk
            },
            "patch": {
                "operationId": "patchCoreV1NamespacedConfigMap",
                "consumes": [JSON_PATCH, MERGE, STRATEGIC, APPLY],
                "produces": produces,
                "parameters": [
                    {"name": "body", "in": "body", "required": true,
                     "schema": {"$ref": "#/definitions/io.k8s.apimachinery.pkg.apis.meta.v1.Patch"}},
                    {"name": "dryRun", "in": "query", "type": "string", "uniqueItems": true},
                    {"name": "fieldManager", "in": "query", "type": "string", "uniqueItems": true},
                    {"name": "force", "in": "query", "type": "boolean", "uniqueItems": true}
                ],
                "responses": {
                    "200": {"description": "OK", "schema": config_map},
                    "201": {"description": "Created", "schema": config_map},
                    "401": {"description": "Unauthorized"}
                },
                "x-kubernetes-action": "patch",
                "x-kubernetes-group-version-kind": gvk
            },
            "parameters": [
                {"name": "name", "in": "path", "required": true, "type": "string", "uniqueItems": true},
                {"name": "namespace", "in": "path", "required": true, "type": "string", "uniqueItems": true},
                {"name": "pretty", "in": "query", "type": "string", "uniqueItems": true}
            ]
        }}
    })
}

/// A recording transport that answers every request with the ConfigMap as JSON.
fn recorder(
    seen: Seen,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let seen = seen.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        seen.borrow_mut().push(Wire {
                            method: wire.method().as_str().to_string(),
                            target: wire.target().to_string(),
                            headers: wire
                                .headers()
                                .iter()
                                .map(|h| {
                                    (
                                        h.name().to_ascii_lowercase(),
                                        String::from_utf8(h.value().to_vec()).unwrap(),
                                    )
                                })
                                .collect(),
                            body: wire.body().map(|b| String::from_utf8(b.to_vec()).unwrap()),
                        });
                        let mut response = ResponseInput::new(
                            200,
                            vec![Header::new("content-type", "application/json")],
                            Arc::from(CONFIG_MAP.as_bytes()),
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

/// `text` with the credential's secret part replaced, wherever it appears.
fn redacted(text: &str) -> String {
    text.replace(SECRET, "[credential]")
}

/// One recorded request for a failure message: method, target, header names, the values
/// of `accept` and `content-type` alone, and the body.
fn shown(wire: &Wire) -> String {
    let headers: Vec<String> = wire
        .headers
        .iter()
        .map(|(name, value)| match name.as_str() {
            "accept" | "content-type" => format!("{name}: {value}"),
            _ => name.clone(),
        })
        .collect();
    let body = wire
        .body
        .as_deref()
        .map_or(String::from("none"), |b| format!("{b:?}"));
    redacted(&format!(
        "{} {} [{}] body {body}",
        wire.method,
        wire.target,
        headers.join(", ")
    ))
}

/// The adapter's reason for a failed attempt: its refusal code and class, where its remedy
/// points, the reason as displayed and any client cause or limit. Adapter reasons never
/// repeat a supplied value; the credential is redacted all the same.
fn described(why: &sdk::Diagnostic) -> String {
    let why = sdk::openapi(why);
    let remedy = why.remedy();
    let mut text = match why.refusal() {
        Some(refusal) => format!("refused {}", refusal.code()),
        None => "failed".to_owned(),
    };
    if let Some(class) = why.class() {
        text += &format!(" ({})", class.as_str());
    }
    text += &format!("; remedy {} at {:?}; {why}", remedy.kind(), remedy.target());
    if let Some(limit) = why.limit() {
        text += &format!("; limit {limit}");
    }
    if let Some(cause) = why.client_message() {
        text += &format!("; client: {cause}");
    }
    redacted(&text)
}

/// A preflight's prediction for a failure message.
fn predicted(preflight: &Preflight) -> String {
    match preflight {
        Preflight::Ready => "ready".into(),
        Preflight::Refused(why) => redacted(&format!(
            "refused {why}; remedy {} at {:?}",
            why.remedy().kind(),
            why.remedy().target()
        )),
        Preflight::Challenge(_) => "a context challenge".into(),
        _ => "another prediction".into(),
    }
}

/// What one invocation did: its values or terminal error, the refusal code when it was
/// refused, the adapter's whole reason, and every request that reached the transport.
struct Dispatch {
    stage: String,
    result: Result<Vec<String>, InvocationError>,
    refusal: Option<String>,
    reason: Option<String>,
    sent: Vec<Wire>,
}
impl Dispatch {
    /// The attempt for a failure message: its stage, terminal, reason and requests.
    fn explain(&self) -> String {
        let terminal = match &self.result {
            Ok(values) => format!("completed with {values:?}"),
            Err(error) => format!("ended {}", error.code()),
        };
        let sent: Vec<String> = self.sent.iter().map(shown).collect();
        format!(
            "{}: {terminal}; reason: {}; sent: [{}]",
            self.stage,
            self.reason.as_deref().unwrap_or("none reported"),
            sent.join("; ")
        )
    }
    /// The challenge of an attempt that sent nothing and asked for context.
    fn challenge(&self) -> Value {
        assert!(self.sent.is_empty(), "{}", self.explain());
        match &self.result {
            Err(error) if error.code() == "CONTEXT_REQUIRED" => sdk::challenge(error),
            _ => panic!("expected CONTEXT_REQUIRED; {}", self.explain()),
        }
    }
    /// The one request of an attempt that completed with the ConfigMap as its output.
    fn one(&self) -> &Wire {
        assert_eq!(self.refusal, None, "{}", self.explain());
        match (&self.result, self.sent.as_slice()) {
            (Ok(values), [wire]) if values == &[CONFIG_MAP] => wire,
            _ => panic!(
                "expected one request and the ConfigMap as output; {}",
                self.explain()
            ),
        }
    }
    /// Whether the one request carries the credential as written, without showing it.
    fn authorized(&self, wire: &Wire) {
        assert!(
            wire.header("authorization") == Some(TOKEN),
            "the credential is not sent as written; {}",
            self.explain()
        );
    }
}
async fn dispatch(stage: String, request: BindingRequest, input: &str) -> Dispatch {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(recorder(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .map(|refusal| refusal.code().to_string());
    let reason = why.as_ref().map(described);
    let sent = seen.borrow().clone();
    Dispatch {
        stage,
        result,
        refusal,
        reason,
        sent,
    }
}

/// The caller's origin alone, and with the credential for it.
fn server() -> Value {
    json!({"server": {"baseUrl": BASE}})
}
fn chosen() -> Value {
    json!({"server": {"baseUrl": BASE}, "credentials": {BASE: {"BearerToken": TOKEN}}})
}

/// A JSON Pointer to the operation at `PATH` and `method`.
fn pointer(method: &str) -> String {
    format!(
        "/paths/{}/{method}",
        PATH.replace('~', "~0").replace('/', "~1")
    )
}

/// Source data embedding the description `text` exactly as given.
fn source(text: &str) -> String {
    json!({"document": text}).to_string()
}

/// The source data of the unmodified publisher description at `KUBE`. The artifact is
/// read, never rewritten; this only checks it is the expected one.
fn original() -> String {
    let text = std::fs::read_to_string(std::env::var("KUBE").unwrap()).unwrap();
    let original: Value = serde_json_compat::from_str(&text).unwrap();
    assert_eq!(original["swagger"], "2.0");
    let consumes = &original["paths"][PATH]["patch"]["consumes"];
    for media in [JSON_PATCH, MERGE, STRATEGIC, APPLY] {
        assert!(
            consumes.as_array().unwrap().iter().any(|m| *m == media),
            "{consumes}"
        );
    }
    source(&text)
}

/// A checked pull of the source `data` into a document holding only it.
async fn pull(data: &str) -> sdk::Pulled {
    sdk::pull_new(&OpenApi::default(), KIND_20, data)
        .await
        .unwrap_or_else(|_| panic!("the pull completes"))
}

/// The GET's projection and its dispatch through the pulled binding.
async fn get(data: &str) {
    let pulled = pull(data).await;
    let report = sdk::result_json(&pulled.result);
    let get = sdk::binding_for(&pulled.result, PATH, "get").expect("the GET target is offered");

    // Projection: the GET's binding places its parameters under their own names and
    // chooses no request media; its operation takes them and no payload.
    let binding = &report["additions"]["bindings"][get.as_str()];
    assert_eq!(binding["data"]["path"], PATH, "{binding}");
    assert_eq!(binding["data"]["method"], "get", "{binding}");
    assert!(binding["data"].get("media").is_none(), "{binding}");
    let operation = &report["additions"]["operations"][binding["operation"].as_str().unwrap()];
    let properties = &operation["input"]["properties"];
    for name in ["name", "namespace", "pretty"] {
        assert!(properties.get(name).is_some(), "{name} {operation}");
    }
    assert!(properties.get("payload").is_none(), "{operation}");

    // Dispatch of the pulled GET: nothing is sent before an origin and its credential are
    // chosen, then one request is sent and the response is its output.
    let read = || BindingRequest::new(pulled.document.clone(), get.clone());
    let input = r#"{"name":"local","namespace":"test","pretty":"true"}"#;
    let stage = |what: &str| format!("GET through binding {get:?} {what}");
    let before = dispatch(stage("without context"), read(), input).await;
    let need = before.challenge();
    assert!(sdk::base_url_offered(&need), "{need}");
    assert!(sdk::credential_origin(&need["schema"]).is_none(), "{need}");
    let partial = dispatch(
        stage("with its origin alone"),
        read().with_context(sdk::context(&server())),
        input,
    )
    .await;
    let need = partial.challenge();
    assert_eq!(
        sdk::credential_origin(&need["schema"]).as_deref(),
        Some(BASE),
        "{need}"
    );
    let done = dispatch(
        stage("with its origin and credential"),
        read().with_context(sdk::context(&chosen())),
        input,
    )
    .await;
    let wire = done.one();
    let explain = done.explain();
    assert_eq!(wire.method, "GET", "{explain}");
    assert_eq!(
        wire.target,
        format!("{BASE}{RESOURCE}?pretty=true"),
        "{explain}"
    );
    done.authorized(wire);
    assert_eq!(wire.header("content-type"), None, "{explain}");
    assert_eq!(wire.body, None, "{explain}");
    if let Some(media) = binding["data"]["responseMedia"].as_str() {
        assert_eq!(media, "application/json", "{binding}");
        assert_eq!(wire.header("accept"), Some(media), "{explain}");
    }
}

/// The PATCH's discovery and the dispatch of authored bindings for it.
async fn patch(data: &str) {
    // Discovery: the PATCH is reported, but omitted until a binding names its media.
    let pulled = pull(data).await;
    let report = sdk::result_json(&pulled.result);
    let omitted = report["report"]["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["details"]["target"] == pointer("patch").as_str())
        .expect("the PATCH target is reported omitted");
    assert_eq!(
        omitted["reasonCode"], "openbindings.openapi.request-media-unchosen",
        "{omitted}"
    );
    let note = omitted.to_string();
    assert!(
        note.contains("/media") && note.contains(MERGE) && note.contains(STRATEGIC),
        "{note}"
    );
    assert!(sdk::binding_for(&pulled.result, PATH, "patch").is_none());

    // Dispatch of an authored PATCH binding: the request media is the binding's alone.
    let authored = |media: Option<&str>, context: Option<&Value>| {
        let mut binding = json!({"path": PATH, "method": "patch",
            "responseMedia": "application/json",
            "input": {"body": "payload", "path": {"namespace": "namespace", "name": "name"}}});
        if let Some(media) = media {
            binding["media"] = json!(media);
        }
        sdk::request(KIND_20, data, &binding, context)
    };
    let stage = |media: Option<&str>, context: Option<&Value>| {
        let context = if context.is_some() { "with" } else { "without" };
        format!("PATCH under media {media:?} {context} context")
    };
    let full = chosen();
    // Before any input, preflight refuses the ambiguous call and admits a chosen one.
    let unchosen = sdk::checked_preflight(&OpenApi::default(), &authored(None, Some(&full)));
    let unchosen = unchosen.unwrap();
    let Preflight::Refused(why) = &unchosen else {
        panic!(
            "a PATCH without media must be refused before input; {}",
            predicted(&unchosen)
        )
    };
    assert_eq!(
        why.code(),
        "request-media-unchosen",
        "{}",
        redacted(&why.to_string())
    );
    let merge = sdk::checked_preflight(&OpenApi::default(), &authored(Some(MERGE), Some(&full)));
    let merge = merge.unwrap();
    assert!(
        matches!(merge, Preflight::Ready),
        "{}: {}",
        stage(Some(MERGE), Some(&full)),
        predicted(&merge)
    );
    let input = format!(r#"{{"payload":{PAYLOAD},"namespace":"test","name":"local"}}"#);
    // Without a choice, under an unimplemented profile, or under an undeclared type, the
    // call is refused, with or without context, and nothing is sent.
    for (media, context, input, code) in [
        (None, None, input.as_str(), "request-media-unchosen"),
        (None, Some(&full), input.as_str(), "request-media-unchosen"),
        (
            Some(APPLY),
            Some(&full),
            r#"{"payload":"e30=","namespace":"test","name":"local"}"#,
            "swagger-profile-unimplemented",
        ),
        (
            Some("application/json"),
            Some(&full),
            r#"{"payload":"e30=","namespace":"test","name":"local"}"#,
            "media-unmatched",
        ),
    ] {
        let refused = dispatch(stage(media, context), authored(media, context), input).await;
        let explain = refused.explain();
        assert!(refused.sent.is_empty(), "{explain}");
        assert_eq!(refused.refusal.as_deref(), Some(code), "{explain}");
        let error = refused.result.as_ref().err().map(InvocationError::code);
        assert_eq!(error, Some("ERR_REFUSED"), "{explain}");
    }
    // An explicit declared algorithm is sent as written, with the payload's exact bytes.
    for media in [MERGE, STRATEGIC, "APPLICATION/Merge-Patch+JSON"] {
        let context = Some(&full);
        let done = dispatch(
            stage(Some(media), context),
            authored(Some(media), context),
            &input,
        )
        .await;
        let wire = done.one();
        let explain = done.explain();
        assert_eq!(wire.method, "PATCH", "{explain}");
        assert_eq!(wire.target, format!("{BASE}{RESOURCE}"), "{explain}");
        assert_eq!(wire.header("content-type"), Some(media), "{explain}");
        assert_eq!(wire.header("accept"), Some("application/json"), "{explain}");
        done.authorized(wire);
        assert_eq!(wire.body.as_deref(), Some(PAYLOAD), "{explain}");
    }
}

#[tokio::test]
async fn a_kubernetes_shaped_pull_offers_the_get_and_omits_the_patch() {
    let pulled = pull(&source(&synthetic().to_string())).await;
    assert_eq!(pulled.targets(), 2);
    assert_eq!(sdk::added(&pulled.result).len(), 1);
    assert_eq!(sdk::omissions(&pulled.result).len(), 1);
}

#[tokio::test]
async fn a_kubernetes_shaped_get_is_sent_through_its_pulled_binding() {
    get(&source(&synthetic().to_string())).await;
}

#[tokio::test]
async fn a_kubernetes_shaped_patch_is_sent_only_under_its_chosen_media() {
    patch(&source(&synthetic().to_string())).await;
}

#[tokio::test]
#[ignore = "requires the unmodified Kubernetes Swagger 2.0 description at KUBE"]
async fn the_kubernetes_original_pull_reports_every_target() {
    let pulled = pull(&original()).await;
    assert_eq!(pulled.targets(), 944);
}

#[tokio::test]
#[ignore = "requires the unmodified Kubernetes Swagger 2.0 description at KUBE"]
async fn the_kubernetes_original_get_is_sent_through_its_pulled_binding() {
    get(&original()).await;
}

#[tokio::test]
#[ignore = "requires the unmodified Kubernetes Swagger 2.0 description at KUBE"]
async fn the_kubernetes_original_patch_is_sent_only_under_its_chosen_media() {
    patch(&original()).await;
}
