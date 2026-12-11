//! Calls through the SDK's checked roles: one-binding documents, a call driver that
//! sends input while it drains output, and checked pulls.
#![allow(dead_code)]
use openbindings::{
    ConformantDocument, Document, ExternalSchema, ExternalSchemas, JsonValue, ValueOutcome,
};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, CanActOnKind, CancellationToken, Context,
    DefaultOperationInvoker, Invocation, InvocationError, OperationRequest, OutputEvent,
};
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_source_pull::{PullError, PullRequest, PullResult, SourcePuller, SourcePullerExt};
use serde_json_compat::{Value, json};

/// The source key of [`document`].
pub const SOURCE: &str = "api";
/// The operation and binding key of [`document`].
pub const BINDING: &str = "target";

/// Exact JSON for a serde value.
pub fn value(v: &Value) -> JsonValue {
    JsonValue::parse(v.to_string()).unwrap()
}

/// A conformant document from its JSON text.
pub fn conformant(text: &str) -> ConformantDocument {
    Document::parse(text)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant document")
}

/// One source of `kind` with `data`, one operation and one binding with `binding` data.
/// Absent data stays absent. Both data are spliced in as written.
pub fn document(kind: &str, data: Option<&str>, binding: Option<&str>) -> ConformantDocument {
    let member = |data: Option<&str>| data.map_or(String::new(), |d| format!(r#","data":{d}"#));
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{"{BINDING}":{{}}}},"sources":{{"{SOURCE}":{{"kind":{kind}{source}}}}},"bindings":{{"{BINDING}":{{"operation":"{BINDING}","source":"{SOURCE}"{binding}}}}}}}"#,
        kind = json!(kind),
        source = member(data),
        binding = member(binding),
    ))
}

/// A source's data embedding `document` as JSON text, at `location` when one is given.
pub fn source_data(document: &Value, location: Option<&str>) -> String {
    let mut data = json!({"document": document});
    if let Some(location) = location {
        data["location"] = json!(location);
    }
    data.to_string()
}

/// The request for [`document`]'s binding, with optional context.
pub fn request(kind: &str, data: &str, binding: &Value, context: Option<&Value>) -> BindingRequest {
    let request = BindingRequest::new(
        document(kind, Some(data), Some(&binding.to_string())),
        BINDING,
    );
    match context {
        Some(context) => request.with_context(self::context(context)),
        None => request,
    }
}

/// An admitted context object.
pub fn context(v: &Value) -> Context {
    Context::try_from(value(v)).expect("admitted context")
}

/// Every value one checked invocation emits, and its terminal. The inputs are sent while
/// output drains, then input closes; a send refused by an ended call stops sending.
pub async fn drive<P: BindingInvoker>(
    provider: &P,
    request: BindingRequest,
    inputs: &[&str],
) -> (Vec<String>, Result<(), InvocationError>) {
    drive_with(provider, request, inputs, CancellationToken::new()).await
}

/// [`drive`] under the caller's cancellation token.
pub async fn drive_with<P: BindingInvoker>(
    provider: &P,
    request: BindingRequest,
    inputs: &[&str],
    control: CancellationToken,
) -> (Vec<String>, Result<(), InvocationError>) {
    let call = provider.invoke(request, control).expect("admitted request");
    run(call, inputs).await
}

/// Drive any invocation as [`drive`] does.
pub async fn run<F: Future<Output = Result<(), InvocationError>>>(
    call: Invocation<F>,
    inputs: &[&str],
) -> (Vec<String>, Result<(), InvocationError>) {
    let control = call.control();
    let (mut input, mut output) = call.split();
    let inputs: Vec<JsonValue> = inputs
        .iter()
        .map(|i| JsonValue::parse(i).unwrap())
        .collect();
    let sending = async move {
        for value in inputs {
            if input.send(value).await.is_err() {
                break;
            }
        }
        input.close();
    };
    let receiving = async {
        let mut values = vec![];
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Output(value) => values.push(value.text().to_owned()),
                OutputEvent::Complete => return (values, Ok(())),
                OutputEvent::Error(error) => return (values, Err(error)),
                OutputEvent::Unvalidated { value, failure } => {
                    values.push(format!("{} {}", failure.code(), value.text()));
                }
                _ => {}
            }
        }
        (values, Err(InvocationError::transport_closed()))
    };
    let result = tokio::join!(sending, receiving).1;
    if let Some(diagnostic) = control.diagnostic()
        && let Some(why) = diagnostic.downcast_ref()
    {
        check_reason(why);
    }
    result
}

/// The default operation invoker over `provider`, with the default evaluator.
pub fn operations<P: BindingInvoker>(
    provider: P,
) -> DefaultOperationInvoker<P, openbindings_json_schema_evaluator::DefaultEvaluator> {
    DefaultOperationInvoker::new(
        provider,
        openbindings_json_schema_evaluator::DefaultEvaluator::new(),
        openbindings::ExternalSchemas::default(),
    )
}

/// Invoke an operation of `document` by name, as [`drive`] does.
pub async fn operate<P: BindingInvoker + CanActOnKind>(
    invoker: &DefaultOperationInvoker<P, openbindings_json_schema_evaluator::DefaultEvaluator>,
    request: OperationRequest,
    inputs: &[&str],
) -> (Vec<String>, Result<(), InvocationError>) {
    let call = invoker
        .invoke(request, CancellationToken::new())
        .expect("admitted request");
    run(call, inputs).await
}

/// The values of a successful call, or its terminal error.
pub async fn values<P: BindingInvoker>(
    provider: &P,
    request: BindingRequest,
    inputs: &[&str],
) -> Result<Vec<String>, InvocationError> {
    let (values, terminal) = drive(provider, request, inputs).await;
    terminal.map(|()| values)
}

/// A checked pull of `source` from `document`.
pub async fn pull<P: SourcePuller>(
    provider: &P,
    document: ConformantDocument,
    source: &str,
) -> Result<(PullResult, ConformantDocument), PullError<P::Error>> {
    provider
        .pull_source(PullRequest::new(document, source), CancellationToken::new())
        .await
        .map(|answer| answer.into_pulled().expect("the pull needs no context"))
}

/// A document holding only `source`, of `kind` with `data`, for a pull to add to.
pub fn empty(kind: &str, data: &str) -> ConformantDocument {
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"{SOURCE}":{{"kind":{},"data":{data}}}}}}}"#,
        json!(kind)
    ))
}

/// A whole result's JSON, for assertions.
pub fn result_json(result: &PullResult) -> Value {
    let value: Value = serde_json_compat::from_str(result.value().value().text()).unwrap();
    for entry in value["report"]["existing"].as_array().into_iter().flatten() {
        let assured = entry["reasonCode"] == "openbindings.openapi.only-unjudged-members";
        assert_eq!(
            entry.get("judgedPartsCurrent"),
            assured.then_some(&Value::Bool(true)),
            "{entry}"
        );
    }
    value
}

/// The challenge carried by a `CONTEXT_REQUIRED` error, as plain JSON.
pub fn challenge(error: &InvocationError) -> Value {
    assert_eq!(error.code(), "CONTEXT_REQUIRED");
    serde_json_compat::from_str(error.data().expect("challenge data").text()).unwrap()
}

/// The schema of each alternative a challenge offers: its `oneOf` branches, or the
/// schema itself when it offers one.
pub fn alternatives(challenge: &Value) -> Vec<Value> {
    let schema = &challenge["schema"];
    match schema.get("oneOf") {
        Some(branches) => branches.as_array().unwrap().clone(),
        None => vec![schema.clone()],
    }
}

/// The origin an alternative asks credentials for, if it asks for any.
pub fn credential_origin(alternative: &Value) -> Option<String> {
    let origins = alternative["properties"]["credentials"]["properties"].as_object()?;
    assert_eq!(origins.len(), 1, "credentials for one origin");
    origins.keys().next().cloned()
}

/// The credential names an alternative requires, under the one origin it names.
pub fn credentials(alternative: &Value) -> Vec<String> {
    match credential_origin(alternative) {
        Some(origin) => {
            let schema = &alternative["properties"]["credentials"]["properties"][origin.as_str()];
            let mut result = names(&schema["required"]);
            for group in schema["allOf"].as_array().into_iter().flatten() {
                result.extend(names(&group["anyOf"][0]["required"]));
            }
            result
        }
        None => vec![],
    }
}

/// The exact scheme set an alternative selects at `security`.
pub fn selected(alternative: &Value) -> Vec<String> {
    let schemes = &alternative["properties"]["security"];
    if schemes.get("const").is_some() {
        return vec![];
    }
    names(&schemes["items"]["enum"])
}

/// The schemas a challenge accepts at `server`: its `oneOf` branches, or the schema itself.
pub fn server_branches(challenge: &Value) -> Vec<Value> {
    let server = &challenge["schema"]["properties"]["server"];
    match server.get("oneOf") {
        Some(branches) => branches.as_array().unwrap().clone(),
        None => vec![server.clone()],
    }
}

/// The server URLs a server challenge offers.
pub fn server_choices(challenge: &Value) -> Vec<String> {
    server_branches(challenge)
        .iter()
        .flat_map(|branch| names(&branch["properties"]["url"]["enum"]))
        .collect()
}

/// Whether a server challenge accepts a base URL of the caller's own: a branch that
/// requires `baseUrl`, a string, and nothing else at `server`.
pub fn base_url_offered(challenge: &Value) -> bool {
    server_branches(challenge).iter().any(|branch| {
        branch["required"] == serde_json_compat::json!(["baseUrl"])
            && branch["properties"]["baseUrl"]["type"] == "string"
            && branch["properties"]
                .as_object()
                .is_some_and(|p| p.len() == 1)
    })
}

fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .map(|names| {
            names
                .iter()
                .map(|n| n.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The result of pulling a source of `kind` with `data` into a document holding only it.
pub async fn pulled<P: SourcePuller>(provider: &P, kind: &str, data: &str) -> PullResult {
    match pull(provider, empty(kind, data), SOURCE).await {
        Ok((result, _)) => result,
        Err(_) => panic!("the pull fails"),
    }
}

/// Each omission's target pointer, status and reason code, from its details.
pub fn omissions(result: &PullResult) -> Vec<(String, String, String)> {
    let report = result_json(result)["report"].clone();
    report["omitted"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            (
                entry["details"]["target"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                entry["status"].as_str().unwrap().to_owned(),
                entry["reasonCode"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// The operations a pull adds, by key.
pub fn added_operations(result: &PullResult) -> serde_json_compat::Map<String, Value> {
    result_json(result)["additions"]["operations"]
        .as_object()
        .cloned()
        .unwrap_or_default()
}

/// The report's `added` entries.
pub fn added(result: &PullResult) -> Vec<Value> {
    result_json(result)["report"]["added"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The provider's own error of a pull it could not complete.
pub fn operational<E>(error: PullError<E>) -> E {
    match error {
        PullError::Provider(openbindings_source_pull::PullFailure::Operational(error)) => error,
        _ => panic!("not an operational pull failure"),
    }
}

/// The key of the binding a pull adds for the target at `path` and `method`.
pub fn binding_for(result: &PullResult, path: &str, method: &str) -> Option<String> {
    result_json(result)["additions"]["bindings"]
        .as_object()?
        .iter()
        .find(|(_, binding)| binding["data"]["path"] == path && binding["data"]["method"] == method)
        .map(|(key, _)| key.clone())
}

/// A pull's result with the prospective document holding every addition.
pub struct Pulled {
    pub result: PullResult,
    pub document: ConformantDocument,
}
impl Pulled {
    /// Exhaustive, with nothing implementation-unsupported and nothing unassessed.
    pub fn complete(&self) -> bool {
        self.result.report().is_complete()
    }
    /// Complete, and no addition discloses a loss.
    pub fn lossless(&self) -> bool {
        self.complete() && added(&self.result).iter().all(|a| a.get("lossy").is_none())
    }
    pub fn exhaustive(&self) -> bool {
        self.result.report().exhaustive()
    }
    /// Every target the pull reports: added, omitted or already bound.
    pub fn targets(&self) -> usize {
        let report = self.result.report();
        let bound = report
            .existing()
            .into_iter()
            .flatten()
            .filter(|e| {
                matches!(
                    e.target(),
                    openbindings_source_pull::ExistingTarget::Binding(_)
                )
            })
            .count();
        report.added().len() + report.omitted().map_or(0, |entries| entries.len()) + bound
    }
    /// The prospective document's exact text.
    pub fn text(&self) -> String {
        self.document.value().text().to_owned()
    }
}

/// A checked pull of `source` from `document`, keeping the prospective document.
pub async fn pull_document<P: SourcePuller>(
    provider: &P,
    document: ConformantDocument,
    source: &str,
) -> Result<Pulled, PullError<P::Error>> {
    pull(provider, document, source)
        .await
        .map(|(result, document)| Pulled { result, document })
}

/// [`pull_document`] of a document holding only a source of `kind` with `data`.
pub async fn pull_new<P: SourcePuller>(
    provider: &P,
    kind: &str,
    data: &str,
) -> Result<Pulled, PullError<P::Error>> {
    pull_document(provider, empty(kind, data), SOURCE).await
}

/// A document holding only the source entry `key` of the document `text`, exactly as
/// written there, under the same key.
pub fn only_source(text: &str, key: &str) -> ConformantDocument {
    let document = JsonValue::parse(text).unwrap();
    let entry = document.at(&format!("/sources/{key}")).unwrap().text();
    conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{{}:{entry}}}}}"#,
        json!(key)
    ))
}

/// The code of a checked source the provider rejects; panics on any other outcome.
pub async fn rejection<C: openbindings_kind_description::SourceChecker>(
    checker: &C,
    kind: &str,
    data: &str,
) -> String {
    rejected(checker, kind, data).await.0
}

/// The code and message with which a check rejects `data` under `kind`.
pub async fn rejected<C: openbindings_kind_description::SourceChecker>(
    checker: &C,
    kind: &str,
    data: &str,
) -> (String, String) {
    use openbindings_kind_description::{CheckResult, SourceCheckerExt};
    let data = JsonValue::parse(data).unwrap();
    let request =
        openbindings_kind_description::CheckSourceRequest::new(kind, Some(data), None).unwrap();
    match checker
        .check_source(request, CancellationToken::new())
        .await
    {
        Ok(CheckResult::Rejected(rejection)) => (
            rejection.code().as_str().unwrap().to_owned(),
            rejection.message().as_str().unwrap().to_owned(),
        ),
        Ok(_) => panic!("the source is accepted"),
        Err(_) => panic!("the check fails without a rejection"),
    }
}

/// Whether a document whose JSON text is `text` is conformant.
pub fn is_conformant(text: &str) -> bool {
    Document::parse(text)
        .ok()
        .and_then(|document| document.validate().ok())
        .is_some_and(|checked| checked.conformant().is_some())
}

/// Whether the JSON text `value` satisfies `schema`, under the default evaluator.
pub fn satisfies(schema: &JsonValue, value: &str) -> bool {
    let uri = "https://schemas.example.invalid/data";
    let resources = ExternalSchemas::new([ExternalSchema {
        uri: uri.into(),
        document: schema.clone(),
    }])
    .unwrap();
    let prepared = resources.prepare(uri, &DefaultEvaluator::new()).unwrap();
    match prepared.evaluate(&JsonValue::parse(value).unwrap()) {
        ValueOutcome::Satisfies => true,
        ValueOutcome::Fails { .. } => false,
        _ => panic!("no verdict for {value}"),
    }
}

use openbindings_openapi::{MessageSpan, Refusal};
#[path = "reason.rs"]
pub mod reason;

pub type Diagnostic = std::sync::Arc<dyn std::error::Error + Send + Sync>;
pub fn openapi(diagnostic: &Diagnostic) -> &openbindings_openapi::OpenApiDiagnostic {
    let why = diagnostic.downcast_ref().expect("OpenAPI diagnostic");
    check_reason(why);
    why
}

/// Walk the displayed reason for every adapter diagnostic encountered by the call driver
/// and conformance replay. The fixed text must come from a static string; everything
/// between fixed pieces must be covered exactly by value spans, on UTF-8 boundaries.
pub fn check_reason(why: &openbindings_openapi::OpenApiDiagnostic) {
    let text = why.to_string();
    let spans = why.message_spans().expect("adapter-built reason");
    if let Some(refusal) = why.refusal() {
        reason::check_class(refusal);
        assert_eq!(why.class(), refusal.class());
        assert_eq!(refusal.message(), Some(text.as_str()));
        assert_eq!(refusal.message_spans(), Some(spans));
    }
    reason::values(&text, spans);
}

pub fn checked_preflight<T>(
    provider: &openbindings_openapi::OpenApi<T>,
    request: &BindingRequest,
) -> Result<openbindings_openapi::Preflight, InvocationError> {
    let result = provider.preflight_details(request, &CancellationToken::new())?;
    if let openbindings_openapi::Preflight::Refused(why) = &result {
        reason::refusal_values(why);
    }
    Ok(result)
}

/// Drive the call to its terminal and read the diagnostic from that attempt.
pub async fn diagnosed<P: BindingInvoker>(
    provider: &P,
    request: BindingRequest,
    inputs: &[&str],
) -> (Result<Vec<String>, InvocationError>, Option<Diagnostic>) {
    let call = provider.invoke(request, CancellationToken::new()).unwrap();
    let control = call.control();
    let (values, terminal) = run(call, inputs).await;
    let why = control.diagnostic();
    (terminal.map(|()| values), why)
}

#[derive(Debug)]
pub enum Call {
    Sent,
    Refused(openbindings_openapi::Refusal),
    Challenge(openbindings_invocation::ContextChallenge),
}

/// Exercise a value the offered binding still cannot send.
pub async fn assert_refused(kind: &str, api: &Value, binding: &Value, input: &Value, code: &str) {
    let request = request(kind, &source_data(api, None), binding, None);
    match openbindings_openapi::OpenApi::default()
        .call_result(&request, Some(&value(input)))
        .await
    {
        Ok(Call::Refused(why)) => assert_eq!(why.code(), code, "{why}"),
        result => panic!("expected {code}, received {result:?}"),
    }
}

/// Observe a real invocation with a transport that answers every dispatched request with 204.
pub trait TestCall {
    async fn call_result(
        &self,
        request: &BindingRequest,
        input: Option<&JsonValue>,
    ) -> Result<Call, InvocationError>;
}
impl<T> TestCall for openbindings_openapi::OpenApi<T> {
    async fn call_result(
        &self,
        request: &BindingRequest,
        input: Option<&JsonValue>,
    ) -> Result<Call, InvocationError> {
        use openbindings_openapi::transport::*;
        let provider = self.share(|request: PreparedRequest, cancellation| async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    |_, _| async {
                        let mut response = ResponseInput::new(
                            204,
                            vec![],
                            [].into(),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            response: Some(response),
                            upload: UploadState::Complete,
                            error_detail: None,
                        }
                    },
                )
                .await
        });
        let inputs: Vec<_> = input.into_iter().map(JsonValue::text).collect();
        let (result, why) = diagnosed(&provider, request.clone(), &inputs).await;
        match result {
            Ok(_) => {
                assert!(why.is_none());
                Ok(Call::Sent)
            }
            Err(error) if error.code() == "ERR_REFUSED" => {
                assert!(error.data().is_none());
                let why = why.expect("the invocation reported its refusal");
                let refusal = openapi(&why).refusal().unwrap();
                assert_eq!(Some(why.to_string().as_str()), refusal.message());
                Ok(Call::Refused(refusal.clone()))
            }
            Err(error) => {
                assert!(why.is_none());
                error.context_required().map(Call::Challenge).ok_or(error)
            }
        }
    }
}
