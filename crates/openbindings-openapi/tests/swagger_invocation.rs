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
//! Beside them, a small description checks that preflight refuses a constant body giving a
//! `readOnly` member as every call does, before any request or credential challenge.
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
use openbindings_invocation::{BindingRequest, CancellationToken, InvocationError};
use openbindings_openapi::{KIND_20, KIND_31, OpenApi, Options, Preflight, Refusal, RefusalClass};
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

/// The origin [`notes`] declares.
const NOTES: &str = "https://notes.example.test";
/// The API key [`notes`] asks for at [`NOTES`].
const KEY: &str = "notes-key";
/// A value a binding writes for a `readOnly` member, which no reason shows.
const WRITTEN: &str = "written-member-value";

/// A secured POST whose JSON body is a `Note` with a `readOnly` `id`, or the `Pinned` subtype
/// its `kind` selects, which adds a `readOnly` `pin`, with an optional `draft` query.
fn notes() -> Value {
    let note = json!({"$ref": "#/definitions/Note"});
    let pin = json!({"properties": {"pin": {"type": "string", "readOnly": true}}});
    json!({
        "swagger": "2.0",
        "info": {"title": "Notes", "version": "1"},
        "host": "notes.example.test",
        "schemes": ["https"],
        "consumes": ["application/json"],
        "produces": ["application/json"],
        "securityDefinitions": {"Key": {"type": "apiKey", "name": "X-Key", "in": "header"}},
        "security": [{"Key": []}],
        "definitions": {
            "Note": {"type": "object", "discriminator": "kind", "required": ["kind"],
                "properties": {
                    "kind": {"type": "string"},
                    "id": {"type": "string", "readOnly": true},
                    "text": {"type": "string"}
                }},
            "Pinned": {"allOf": [note, pin]}
        },
        "paths": {"/notes": {"post": {
            "parameters": [
                {"in": "body", "name": "note", "required": true, "schema": note},
                {"in": "query", "name": "draft", "type": "string"}
            ],
            "responses": {"200": {"description": "OK", "schema": {"type": "object"}}}
        }}}
    })
}

/// The request for a binding of the POST at `/notes` in the `kind` description `api`, with
/// the member map `input`.
fn post(kind: &str, api: &Value, input: &Value, context: Option<&Value>) -> BindingRequest {
    let binding = json!({"path": "/notes", "method": "post", "input": input});
    sdk::request(kind, &source(&api.to_string()), &binding, context)
}

/// The request for a binding of the POST in [`notes`] with the member map `input`.
fn note(input: &Value, context: Option<&Value>) -> BindingRequest {
    post(KIND_20, &notes(), input, context)
}

/// The credential [`notes`] asks for.
fn keyed() -> Value {
    json!({"credentials": {NOTES: {"Key": KEY}}})
}

/// The refusal of a call under `options` that ended `ERR_REFUSED` and sent nothing.
async fn refused(stage: &str, options: Options, request: BindingRequest, input: &str) -> Refusal {
    let seen = Seen::default();
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(recorder(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let sent: Vec<String> = seen.borrow().iter().map(shown).collect();
    let error = result.as_ref().err().map(InvocationError::code);
    let listed = sent.join("; ");
    assert_eq!(error, Some("ERR_REFUSED"), "{stage}: sent [{listed}]");
    assert!(sent.is_empty(), "{stage}: sent [{listed}]");
    let why = why.unwrap_or_else(|| panic!("{stage}: no reason reported"));
    let refusal = sdk::openapi(&why).refusal();
    refusal.unwrap_or_else(|| panic!("{stage}: {why}")).clone()
}

/// Check that `why` refuses the body member at `member` as `readOnly` at `declared`, with
/// its remedy at `remedy`, and shows no value written for it.
fn read_only(stage: &str, why: &Refusal, member: &str, declared: &str, remedy: (&str, &str)) {
    let message = why.to_string();
    assert_eq!(why.code(), "body-unsendable", "{stage}: {message}");
    let cannot = Some(RefusalClass::CannotBeSent);
    assert_eq!(why.class(), cannot, "{stage}: {message}");
    let action = (why.remedy().kind(), why.remedy().target());
    assert_eq!(action, remedy, "{stage}: {message}");
    assert!(message.contains(member), "{stage}: {message}");
    assert!(message.contains("readOnly"), "{stage}: {message}");
    assert!(message.contains(declared), "{stage}: {message}");
    assert!(!message.contains(WRITTEN), "{stage}: shows the value");
}

/// A constant body giving a `readOnly` member, declared by the body's model or by the
/// subtype its constant `kind` selects, is in every call, so every call refuses it. Preflight
/// predicts that refusal, with or without the credential, as the same reason, and neither
/// sends a request nor asks for the credential. A query beside the body, constant or taken
/// from input, leaves the body as it is, and a source read once predicts the same refusal.
/// The reason names the member's place in the binding data and the declaring schema, never
/// the written value.
#[tokio::test]
async fn a_swagger_constant_body_with_a_read_only_member_is_refused_by_preflight_as_by_a_call() {
    let credential = keyed();
    let control = CancellationToken::new();
    for (constant, member, declared) in [
        (
            json!({"kind": "Note", "id": WRITTEN, "text": "t"}),
            "/id",
            "/definitions/Note/properties/id",
        ),
        (
            json!({"kind": "Pinned", "text": "t", "pin": WRITTEN}),
            "/pin",
            "/definitions/Pinned/allOf/1/properties/pin",
        ),
    ] {
        let alone = json!({"body": {"const": constant}});
        let beside = json!({"body": {"const": constant}, "query": {"draft": {"const": "d"}}});
        let taking = json!({"body": {"const": constant}, "query": {"draft": "draft"}});
        let place = format!("/input/body/const{member}");
        let remedy = ("bindingData", place.as_str());
        let literal = format!("{member} of the binding's literal body");
        for (map, input, given) in [
            ("alone", &alone, "{}"),
            ("beside a constant query", &beside, "{}"),
            ("beside an input query", &taking, r#"{"draft":"yes"}"#),
        ] {
            for context in [None, Some(&credential)] {
                let stage = format!("constant {member} {map} with context {}", context.is_some());
                let preflight = sdk::checked_preflight(&OpenApi::default(), &note(input, context));
                let preflight = preflight.unwrap();
                let Preflight::Refused(predicted_why) = &preflight else {
                    panic!("{stage}: preflight {}", predicted(&preflight));
                };
                let call = refused(&stage, Options::default(), note(input, context), given).await;
                for why in [predicted_why, &call] {
                    read_only(&stage, why, &literal, declared, remedy);
                }
                assert_eq!(predicted_why.to_string(), call.to_string(), "{stage}");
            }
            let stage = format!("constant {member} {map} through a prepared source");
            let source = note(input, None).interface.source(sdk::SOURCE).unwrap();
            let prepared = OpenApi::default().prepare_source(source, &control);
            let preflight = prepared.preflight_details(sdk::BINDING, &control).unwrap();
            let Preflight::Refused(why) = &preflight else {
                panic!("{stage}: {}", predicted(&preflight));
            };
            read_only(&stage, why, &literal, declared, remedy);
        }
    }
}

/// Controls for the constant `readOnly` check. A constant body with no `readOnly` member, under
/// a `kind` that selects no subtype, is predicted to need the credential, then ready, alone
/// or beside an input query, and is sent as written once the credential is supplied.
/// Preflight reads no body taking input, so a `readOnly` member from input or through the rest
/// slot is predicted as before. The call refuses each by its place before asking for the
/// credential. An OpenAPI 3.1 body has no Swagger body schema, so a constant one with a
/// `readOnly` member is predicted as before.
#[tokio::test]
async fn a_swagger_valid_constant_body_is_sent_and_a_body_taking_input_is_checked_by_the_call() {
    let credential = keyed();
    let constant = json!({"kind": "Note", "text": "t"});
    let input = json!({"body": {"const": constant}});
    let taking = json!({"body": {"const": constant}, "query": {"draft": "draft"}});
    let from_input = json!({"body": "note"});
    let note_input = json!({"note": {"kind": "Note", "id": WRITTEN, "text": "t"}});
    let note_input = note_input.to_string();
    let rest = json!({"body": "*"});
    let rest_input = json!({"kind": "Note", "id": WRITTEN, "text": "t"}).to_string();
    let swagger = notes();
    let openapi = json!({
        "openapi": "3.1.0",
        "info": {"title": "Notes", "version": "1"},
        "servers": [{"url": NOTES}],
        "components": {"securitySchemes": {
            "Key": {"type": "apiKey", "name": "X-Key", "in": "header"}
        }},
        "security": [{"Key": []}],
        "paths": {"/notes": {"post": {
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object",
                "properties": {"id": {"type": "string", "readOnly": true}}
            }}}},
            "responses": {"200": {"description": "OK"}}
        }}}
    });
    let stored = json!({"body": {"const": {"id": WRITTEN}}});
    for (kind, api, map) in [
        (KIND_20, &swagger, &input),
        (KIND_20, &swagger, &taking),
        (KIND_20, &swagger, &from_input),
        (KIND_20, &swagger, &rest),
        (KIND_31, &openapi, &stored),
    ] {
        for context in [None, Some(&credential)] {
            let stage = format!(
                "preflight of {kind} {map} with context {}",
                context.is_some()
            );
            let request = post(kind, api, map, context);
            let preflight = sdk::checked_preflight(&OpenApi::default(), &request);
            let preflight = preflight.unwrap();
            let expected = matches!(
                (context, &preflight),
                (None, Preflight::Challenge(_)) | (Some(_), Preflight::Ready)
            );
            assert!(expected, "{stage}: {}", predicted(&preflight));
        }
    }

    let stage = |context: &str| format!("valid constant body {context}");
    let before = dispatch(stage("without context"), note(&input, None), "{}").await;
    let need = before.challenge();
    assert_eq!(
        sdk::credential_origin(&need["schema"]).as_deref(),
        Some(NOTES),
        "{need}"
    );
    for (map, given, query) in [
        (&input, "{}", ""),
        (&taking, r#"{"draft":"yes"}"#, "?draft=yes"),
    ] {
        let at = stage(&format!("{map} with the credential"));
        let done = dispatch(at, note(map, Some(&credential)), given).await;
        let wire = done.one();
        let explain = done.explain();
        assert_eq!(wire.method, "POST", "{explain}");
        assert_eq!(wire.target, format!("{NOTES}/notes{query}"), "{explain}");
        assert_eq!(wire.header("x-key"), Some(KEY), "{explain}");
        assert_eq!(
            wire.header("content-type"),
            Some("application/json"),
            "{explain}"
        );
        assert_eq!(
            wire.body.as_deref(),
            Some(constant.to_string().as_str()),
            "{explain}"
        );
    }

    let declared = "/definitions/Note/properties/id";
    for (map, given, at, remedy) in [
        (
            &from_input,
            note_input.as_str(),
            "The body member at /note/id",
            ("input", "/note/id"),
        ),
        (
            &rest,
            rest_input.as_str(),
            "The body member at /id",
            ("input", "/id"),
        ),
    ] {
        for context in [None, Some(&credential)] {
            let stage = format!("call of {map} with context {}", context.is_some());
            let why = refused(&stage, Options::default(), note(map, context), given).await;
            read_only(&stage, &why, at, declared, remedy);
        }
    }
}

/// The walk's other outcomes reach preflight for a constant body as they reach the call. A
/// reference that does not resolve and decides a constant member, and a budget too small for
/// the walk, refuse both with the same reason, which shows no value. A cancelled preflight of
/// a source read once ends cancelled.
#[tokio::test]
async fn a_swagger_constant_body_meets_the_read_only_walk_outcomes_in_preflight() {
    let mut unresolved = notes();
    unresolved["definitions"]["Note"]["properties"]["owner"] =
        json!({"$ref": "#/definitions/Missing"});
    let owner = json!({"body": {"const": {"kind": "Note", "text": "t", "owner": WRITTEN}}});
    let swagger = notes();
    let id = json!({"body": {"const": {"kind": "Note", "id": WRITTEN, "text": "t"}}});
    let mut small = Options::default();
    small.limits.schema_fact_work = 4;
    for (stage, options, api, input, code, reason) in [
        (
            "an unresolved reference",
            Options::default(),
            &unresolved,
            &owner,
            "parameter-declaration-unusable",
            "does not resolve",
        ),
        (
            "a small budget",
            small,
            &swagger,
            &id,
            "description-limit",
            "Checking the body for readOnly properties",
        ),
    ] {
        let provider = OpenApi::new(options.clone()).unwrap();
        let preflight = sdk::checked_preflight(&provider, &post(KIND_20, api, input, None));
        let preflight = preflight.unwrap();
        let Preflight::Refused(predicted_why) = &preflight else {
            panic!("{stage}: preflight {}", predicted(&preflight));
        };
        let call = refused(stage, options, post(KIND_20, api, input, None), "{}").await;
        let message = call.to_string();
        for why in [predicted_why, &call] {
            assert_eq!(why.code(), code, "{stage}: {why}");
        }
        assert_eq!(predicted_why.to_string(), message, "{stage}");
        assert!(message.contains(reason), "{stage}: {message}");
        assert!(!message.contains(WRITTEN), "{stage}: shows the value");
    }
    let live = CancellationToken::new();
    let source = note(&id, None).interface.source(sdk::SOURCE).unwrap();
    let prepared = OpenApi::default().prepare_source(source, &live);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let error = prepared
        .preflight_details(sdk::BINDING, &cancelled)
        .unwrap_err();
    assert_eq!(error.code(), InvocationError::cancelled().code());
}

const COLLECTION: &str = "/api/v1/namespaces/{namespace}/configmaps";
const WILDCARD_NOTE: &str = "openbindings.openapi.wildcard-request-json";

/// Exercise actual generated bindings. The response election and request-body
/// convention are independent despite both using application/json on the wire.
async fn wildcard_writes(data: &str, refresh: bool) {
    let pulled = pull(data).await;
    let report = sdk::result_json(&pulled.result);
    let checked = if refresh {
        let again = sdk::pull_document(&OpenApi::default(), pulled.document.clone(), sdk::SOURCE)
            .await
            .unwrap();
        assert!(sdk::added(&again.result).is_empty());
        Some(sdk::result_json(&again.result))
    } else {
        None
    };
    for (method, path, resource, parameter) in [
        ("post", COLLECTION, "/api/v1/namespaces/test/configmaps", ""),
        ("put", PATH, RESOURCE, r#""name":"local","#),
    ] {
        let key =
            sdk::binding_for(&pulled.result, path, method).expect("a projected wildcard write");
        let binding = &report["additions"]["bindings"][key.as_str()];
        assert!(binding["data"].get("media").is_none(), "{binding}");
        let added = report["report"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["binding"] == key)
            .unwrap();
        let notes = added["lossy"].as_array().unwrap();
        let note = notes
            .iter()
            .find(|n| n["reasonCode"] == WILDCARD_NOTE)
            .unwrap();
        assert_eq!(
            note["details"],
            json!({"range":"*/*","media":"application/json"})
        );
        if let Some(checked) = checked.as_ref() {
            let row = checked["report"]["existing"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["binding"] == key)
                .unwrap();
            assert_eq!(row["status"], "current", "{row}");
            assert!(row.get("proposal").is_none(), "{row}");
            let kept = row["notices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|n| n["code"] == WILDCARD_NOTE)
                .unwrap();
            assert_eq!(kept["details"], note["details"]);
            assert_eq!(kept["message"], note["message"]);
        }
        let input = format!(r#"{{{parameter}"namespace":"test","payload":{CONFIG_MAP}}}"#);
        let done = dispatch(
            format!("{method} through {key}"),
            BindingRequest::new(pulled.document.clone(), key).with_context(sdk::context(&chosen())),
            &input,
        )
        .await;
        let wire = done.one();
        done.authorized(wire);
        assert_eq!(wire.method, method.to_uppercase());
        assert_eq!(wire.target, format!("{BASE}{resource}"));
        assert_eq!(wire.header("content-type"), Some("application/json"));
        assert_eq!(wire.header("accept"), Some("application/json"));
        assert_eq!(wire.body.as_deref(), Some(CONFIG_MAP));
    }
}

#[tokio::test]
async fn a_wildcard_write_uses_json_without_pinning_the_convention_on_pull_or_refresh() {
    let mut api = synthetic();
    let mut operation = api["paths"][PATH]["get"].clone();
    operation["parameters"] = json!([{"name":"body","in":"body","required":true,
        "schema":{"$ref":"#/definitions/io.k8s.api.core.v1.ConfigMap"}}]);
    operation["operationId"] = json!("replaceConfigMap");
    api["paths"][PATH]["put"] = operation.clone();
    operation["operationId"] = json!("createConfigMap");
    api["paths"][COLLECTION] =
        json!({"post":operation,"parameters":[api["paths"][PATH]["parameters"][1]]});
    wildcard_writes(&source(&api.to_string()), true).await;
}

#[tokio::test]
#[ignore = "requires the unmodified Kubernetes Swagger 2.0 description at KUBE"]
async fn the_kubernetes_original_post_and_put_are_sent_through_their_pulled_bindings() {
    wildcard_writes(&original(), false).await;
}

const COLLISION: &str = "path-concrete-collision";

fn fixed_route(method: &str, name: &str) -> Value {
    let mut binding = json!({"path": PATH, "method": method, "responseMedia":"application/json",
        "input":{"path":{"namespace":{"const":"test"},"name":{"const":name}}}});
    if method == "patch" {
        binding["media"] = json!(MERGE);
        binding["input"]["body"] = json!("payload");
    }
    binding
}

fn competing_routes() -> Value {
    let mut doc = synthetic();
    let operation = json!({"responses":{"200":{"description":"OK"}}});
    doc["paths"][RESOURCE] = json!({"get":operation, "patch":operation});
    doc
}

#[tokio::test]
async fn constant_route_preflight_matches_the_call_without_requesting_a_useless_key() {
    let data = source(&competing_routes().to_string());
    for method in ["get", "patch"] {
        let binding = fixed_route(method, "local");
        let request = |context: Option<&Value>| sdk::request(KIND_20, &data, &binding, context);
        let api = OpenApi::default();
        assert!(matches!(
            sdk::checked_preflight(&api, &request(None)),
            Ok(Preflight::Challenge(_))
        ));
        let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
        let input = if method == "get" { "{}" } else { &payload };
        for context in [server(), chosen()] {
            let call = dispatch(method.into(), request(Some(&context)), input).await;
            assert_eq!(
                call.refusal.as_deref(),
                Some(COLLISION),
                "{}",
                call.explain()
            );
            assert!(call.sent.is_empty());
            let result = sdk::checked_preflight(&api, &request(Some(&context))).unwrap();
            let Preflight::Refused(reason) = &result else {
                panic!("{}", predicted(&result))
            };
            assert_eq!(reason.code(), COLLISION);
            assert_eq!(reason.remedy().kind(), "bindingData");
            assert_eq!(reason.remedy().target(), "/input/path");
            assert!(!reason.to_string().contains(SECRET));
        }
        let other = fixed_route(method, "other");
        let request = |context: &Value| sdk::request(KIND_20, &data, &other, Some(context));
        assert!(matches!(
            sdk::checked_preflight(&api, &request(&server())),
            Ok(Preflight::Challenge(_))
        ));
        assert!(matches!(
            sdk::checked_preflight(&api, &request(&chosen())),
            Ok(Preflight::Ready)
        ));
        let call = dispatch(method.into(), request(&chosen()), input).await;
        let wire = call.one();
        assert!(wire.target.ends_with("/configmaps/other"));
        call.authorized(wire);
        if method == "patch" {
            assert_eq!(wire.body.as_deref(), Some(PAYLOAD));
        }
    }
}

#[tokio::test]
async fn constant_route_diagnostics_point_to_the_map_only_when_all_slots_are_constant() {
    let data = source(&competing_routes().to_string());
    let mut binding = fixed_route("get", "local");
    let request = |b: &Value| sdk::request(KIND_20, &data, b, Some(&chosen()));
    let fixed = dispatch("fixed".into(), request(&binding), "{}").await;
    assert!(
        fixed
            .explain()
            .contains(r#"remedy bindingData at "/input/path";"#),
        "{}",
        fixed.explain()
    );
    binding["input"]["path"]["name"] = json!("key");
    assert!(matches!(
        sdk::checked_preflight(&OpenApi::default(), &request(&binding)),
        Ok(Preflight::Ready)
    ));
    let mixed = dispatch("mixed".into(), request(&binding), r#"{"key":"local"}"#).await;
    assert_eq!(mixed.refusal.as_deref(), Some(COLLISION));
    assert!(mixed.explain().contains(r#"remedy input at "";"#));
    let sent = dispatch("mixed".into(), request(&binding), r#"{"key":"other"}"#).await;
    assert!(sent.one().target.ends_with("/configmaps/other"));
}

#[tokio::test]
async fn constant_route_preflight_uses_the_selected_scheme_and_preserves_cancellation() {
    let op = json!({"schemes":["https"],"responses":{"200":{"description":"OK"}}});
    let mut template = op.clone();
    template["schemes"] = json!(["https", "http"]);
    template["parameters"] = json!([{"in":"path","name":"id","required":true,"type":"string"}]);
    let data = sdk::source_data(
        &json!({"swagger":"2.0","host":"fields.example.test","basePath":"/v1",
        "produces":["application/json"],"paths":{"/x/{id}":{"get":template},"/x/new":{"get":op}}}),
        None,
    );
    let binding = json!({"path":"/x/{id}","method":"get","input":{"path":{"id":{"const":"new"}}}});
    // The caller's choice of scheme, then none, which uses the declared https.
    for (scheme, chosen) in [("http", true), ("https", true), ("https", false)] {
        let context = json!({"server":{"url":format!("{scheme}://fields.example.test/v1")}});
        let request = || sdk::request(KIND_20, &data, &binding, chosen.then_some(&context));
        let api = OpenApi::default();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(
            api.preflight_details(&request(), &cancelled)
                .unwrap_err()
                .code(),
            InvocationError::cancelled().code()
        );
        let found = sdk::checked_preflight(&api, &request()).unwrap();
        let call = dispatch(scheme.into(), request(), "{}").await;
        if scheme == "https" {
            let Preflight::Refused(reason) = &found else {
                panic!("{}", predicted(&found))
            };
            assert_eq!(reason.code(), COLLISION);
            assert_eq!(reason.remedy().target(), "/input/path/id/const");
            assert_eq!(call.refusal.as_deref(), Some(COLLISION));
            assert!(call.sent.is_empty());
        } else {
            assert!(matches!(found, Preflight::Ready));
            assert_eq!(call.sent.len(), 1);
            assert_eq!(call.sent[0].target, "http://fields.example.test/v1/x/new");
        }
    }
}

#[tokio::test]
async fn constant_route_keeps_prior_credential_refusals_and_never_invents_a_required_key() {
    let binding = fixed_route("get", "local");
    let mut context = chosen();
    context["credentials"][BASE]["BearerToken"] = json!(" trailing ");
    let mut api = competing_routes();
    let data = source(&api.to_string());
    let invalid = sdk::request(KIND_20, &data, &binding, Some(&context));
    let found = sdk::checked_preflight(&OpenApi::default(), &invalid).unwrap();
    assert!(matches!(found, Preflight::Refused(why) if why.code()=="credential-unsendable"));
    let call = dispatch("invalid credential".into(), invalid, "{}").await;
    assert_eq!(call.refusal.as_deref(), Some("credential-unsendable"));
    assert!(call.sent.is_empty());

    // The client needs a real credential to process this required parameter
    // before reaching the comparison. Leave that determination to the call.
    api["securityDefinitions"]["BearerToken"]["name"] = json!("x-api-key");
    api["paths"][PATH]["get"]["parameters"] =
        json!([{"name":"x-api-key", "in":"header", "required":true,"type":"string"}]);
    let data = source(&api.to_string());
    let request =
        |name: &str, c: &Value| sdk::request(KIND_20, &data, &fixed_route("get", name), Some(c));
    assert!(matches!(
        sdk::checked_preflight(&OpenApi::default(), &request("local", &server())),
        Ok(Preflight::Challenge(_))
    ));
    let call = dispatch("required key".into(), request("local", &chosen()), "{}").await;
    assert_eq!(call.refusal.as_deref(), Some(COLLISION));
    assert!(call.sent.is_empty());
    let allowed = dispatch("required key".into(), request("other", &chosen()), "{}").await;
    assert!(allowed.one().header("x-api-key") == Some(TOKEN));
}
