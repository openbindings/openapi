//! Swagger 2.0 `Content-Type` header parameters beside a body whose field the adapter writes.
//! The binding draft (§5) never takes a value for such a parameter, never lets it choose a
//! format, and requires the field the adapter writes when it is omitted to respect its
//! applicable constraints. An `enum` is such a constraint; a `default` alone is not, and
//! never supplies the field. A body whose elected JSON type the `enum` does not list, under
//! a declared `consumes`, the `*/*` JSON convention or an explicit `media`, is refused before
//! any request, and the reason names both types and the declarations. The same binding still
//! sends a call that leaves an optional body out, with no `Content-Type` and no body.
//! Controls keep what is sent today: a listed type, a default alone, the effective
//! declaration after inheritance and override, OpenAPI 3.x, which ignores the parameter, a
//! pull that keeps every target, the client used directly, and the refusals, security and
//! cancellation around the rule. Preflight refuses only a conflict every call meets. Where
//! the draft leaves an answer open, a test checks only what every answer keeps: nothing
//! outside the `enum` is sent. Every call drives a real provider over the recording host,
//! so what would reach the wire is observed and nothing leaves the process.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, InvocationError,
};
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, OpenApi, Preflight, Refusal};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire};

const PATH: &str = "/notes";
const ORIGIN: &str = "https://notes.example.test";
const TARGET: &str = "https://notes.example.test/notes";
const JSON: &str = "application/json";
/// A type no JSON body is, which the adapter never writes for one.
const TAR: &str = "application/x-tar";
const PAYLOAD: &str = r#"{"text":"t"}"#;
/// Input that leaves every member out, the optional body among them.
const OMITTED: &str = "{}";
/// The operation's `Content-Type` parameter, after its body parameter.
const PARAMETER: &str = "/paths/~1notes/post/parameters/1";
/// The operation's own `consumes`.
const CONSUMES: &str = "/paths/~1notes/post/consumes";
/// The Path Item's first parameter.
const PATH_PARAMETER: &str = "/paths/~1notes/parameters/0";
/// The API key [`secured`] asks for, which no reason shows.
const KEY: &str = "notes-key";

/// One POST at [`PATH`] on its own host. Its body parameter takes an object, required when
/// `required` is; `content_type`, when given, is the operation's parameter after it, and
/// `consumes`, when given, is the operation's own list.
fn swagger(required: bool, consumes: Option<Value>, content_type: Option<Value>) -> Value {
    let body = json!({"name": "note", "in": "body", "required": required,
        "schema": {"type": "object", "properties": {"text": {"type": "string"}}}});
    let mut operation = json!({
        "operationId": "postNote",
        "parameters": [body],
        "responses": {"204": {"description": "empty"}}
    });
    if let Some(declared) = content_type {
        operation["parameters"]
            .as_array_mut()
            .unwrap()
            .push(declared);
    }
    if let Some(consumes) = consumes {
        operation["consumes"] = consumes;
    }
    json!({
        "swagger": "2.0",
        "info": {"title": "Notes", "version": "1"},
        "host": "notes.example.test",
        "schemes": ["https"],
        "paths": {PATH: {"post": operation}}
    })
}

/// [`swagger`] with an optional body under `consumes: [application/json]`.
fn declared(content_type: Value) -> Value {
    swagger(false, Some(json!([JSON])), Some(content_type))
}

/// [`declared`] behind an API key in `X-Key`.
fn secured(content_type: Value) -> Value {
    let mut api = declared(content_type);
    api["securityDefinitions"] =
        json!({"Key": {"type": "apiKey", "name": "X-Key", "in": "header"}});
    api["security"] = json!([{"Key": []}]);
    api
}

/// A string header parameter named `name`, with the declaration members of `members`.
fn header(name: &str, members: Value) -> Value {
    let mut declared = json!({"name": name, "in": "header", "type": "string"});
    for (key, value) in members.as_object().unwrap() {
        declared[key.as_str()] = value.clone();
    }
    declared
}

/// An optional `Content-Type` parameter whose `enum` is `values`.
fn listed(values: &[&str]) -> Value {
    header("Content-Type", json!({"enum": values}))
}

/// An optional `Content-Type` parameter with only a `default`.
fn defaulted(value: &str) -> Value {
    header("Content-Type", json!({"default": value}))
}

/// Binding data taking the native request.
fn native() -> Value {
    json!({"path": PATH, "method": "post"})
}

/// Binding data placing the input member `payload` as the body, under `media` when given.
fn mapped(media: Option<&str>) -> Value {
    let mut data = json!({"path": PATH, "method": "post", "input": {"body": "payload"}});
    if let Some(media) = media {
        data["media"] = json!(media);
    }
    data
}

/// The input that supplies [`PAYLOAD`] as the body through `binding`.
fn with_body(binding: &Value) -> String {
    let member = if binding.get("input").is_some() {
        "payload"
    } else {
        "body"
    };
    format!(r#"{{"{member}":{PAYLOAD}}}"#)
}

/// The request for a binding of `kind` with `binding` data over the description `api`.
fn request(kind: &str, api: &Value, binding: &Value, context: Option<&Value>) -> BindingRequest {
    sdk::request(kind, &sdk::source_data(api, None), binding, context)
}

/// Whether a written `Content-Type` is the listed `member`: equal ignoring ASCII case and
/// the optional whitespace around a parameter.
fn same_label(written: &str, member: &str) -> bool {
    let bare =
        |text: &str| -> String { text.chars().filter(|c| !matches!(c, ' ' | '\t')).collect() };
    bare(written).eq_ignore_ascii_case(&bare(member))
}

/// What one invocation did: its values or terminal error, the adapter's refusal, and every
/// request that reached the recording host.
struct Attempt {
    stage: String,
    result: Result<Vec<String>, InvocationError>,
    refusal: Option<Refusal>,
    sent: Vec<Wire>,
}
impl Attempt {
    /// The attempt for a failure message: its stage, terminal, refusal and requests.
    fn explain(&self) -> String {
        let terminal = match &self.result {
            Ok(values) => format!("completed with {values:?}"),
            Err(error) => format!("ended {}", error.code()),
        };
        let reason = self.refusal.as_ref().map_or_else(
            || "none reported".to_owned(),
            |why| format!("{} at {:?}: {why}", why.code(), why.remedy().target()),
        );
        let sent: Vec<String> = self
            .sent
            .iter()
            .map(|wire| {
                let labels: Vec<&str> = wire
                    .headers
                    .iter()
                    .filter(|(name, _)| name == "content-type")
                    .map(|(_, value)| value.as_str())
                    .collect();
                format!(
                    "{} {} content-type {labels:?} body {:?}",
                    wire.method, wire.target, wire.body
                )
            })
            .collect();
        format!(
            "{}: {terminal}; reason: {reason}; sent: {sent:?}",
            self.stage
        )
    }
    /// That nothing was sent and the call did not complete, whatever stopped it.
    fn unsent(&self) {
        let explain = self.explain();
        assert!(self.sent.is_empty(), "{explain}");
        assert!(self.result.is_err(), "{explain}");
    }
    /// The refusal of an attempt that ended `ERR_REFUSED` and sent nothing.
    fn refused(&self) -> &Refusal {
        let explain = self.explain();
        assert!(self.sent.is_empty(), "{explain}");
        let error = self.result.as_ref().err().map(InvocationError::code);
        assert_eq!(error, Some("ERR_REFUSED"), "{explain}");
        self.refusal
            .as_ref()
            .unwrap_or_else(|| panic!("no refusal reported; {explain}"))
    }
    /// That the attempt sent nothing and was refused with `code`.
    fn refused_with(&self, code: &str) {
        assert_eq!(self.refused().code(), code, "{}", self.explain());
    }
    /// The refusal of a body whose written JSON type the `Content-Type` enum does not list.
    /// Its reason names both types, and each of `declarations` by one of its JSON Pointers,
    /// in the text or as where the remedy points.
    fn conflict(&self, declarations: &[&[&str]]) -> &Refusal {
        let why = self.refused();
        let explain = self.explain();
        let text = why.to_string();
        let lower = text.to_ascii_lowercase();
        for media in [TAR, JSON] {
            assert!(lower.contains(media), "the reason names {media}; {explain}");
        }
        let remedy = why.remedy().target();
        for group in declarations {
            assert!(
                group
                    .iter()
                    .any(|at| text.contains(*at) || remedy.starts_with(*at)),
                "the reason identifies one of {group:?}; {explain}"
            );
        }
        why
    }
    /// The one request of an attempt that completed with no value.
    fn one(&self) -> &Wire {
        let explain = self.explain();
        assert!(self.refusal.is_none(), "{explain}");
        match (&self.result, self.sent.as_slice()) {
            (Ok(values), [wire]) if values.is_empty() => {
                assert_eq!(wire.method, "POST", "{explain}");
                assert_eq!(wire.target, TARGET, "{explain}");
                wire
            }
            _ => panic!("expected one request; {explain}"),
        }
    }
    /// That one request carried [`PAYLOAD`] as written in one `Content-Type: application/json`.
    fn json(&self) -> &Wire {
        let wire = self.one();
        let explain = self.explain();
        assert_eq!(wire.header("content-type"), Some(JSON), "{explain}");
        assert_eq!(wire.body.as_deref(), Some(PAYLOAD), "{explain}");
        wire
    }
    /// That one request carried no `Content-Type` and no content.
    fn bodyless(&self) -> &Wire {
        let wire = self.one();
        let explain = self.explain();
        assert_eq!(wire.header("content-type"), None, "{explain}");
        assert!(wire.body.as_deref().is_none_or(str::is_empty), "{explain}");
        wire
    }
}

/// Invoke `request` once with `input` through a provider over the recording host.
async fn attempt(stage: impl Into<String>, request: BindingRequest, input: &str) -> Attempt {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    let sent = seen.borrow().clone();
    Attempt {
        stage: stage.into(),
        result,
        refusal,
        sent,
    }
}

/// A body `binding` supplies under `api` meets the conflict and sends nothing; the same
/// binding still sends the call that leaves the optional body out.
async fn conflicted(stage: &str, api: &Value, binding: &Value, declarations: &[&[&str]]) {
    let request = || self::request(KIND_20, api, binding, None);
    attempt(
        format!("{stage} with a body"),
        request(),
        &with_body(binding),
    )
    .await
    .conflict(declarations);
    attempt(format!("{stage} without a body"), request(), OMITTED)
        .await
        .bodyless();
}

/// A body `binding` supplies under `api` is sent as JSON, and a call that leaves the
/// optional body out is sent without one.
async fn sent(stage: &str, api: &Value, binding: &Value) {
    let request = || self::request(KIND_20, api, binding, None);
    attempt(
        format!("{stage} with a body"),
        request(),
        &with_body(binding),
    )
    .await
    .json();
    attempt(format!("{stage} without a body"), request(), OMITTED)
        .await
        .bodyless();
}

/// JSON is elected by a declared `consumes`, as written or in another case, inherited from
/// the entry document, or by the kind's convention for a sole `*/*`, and is written for an
/// explicit `media` naming it. An enum, however long and however its parameter's name is
/// spelled, that lists no JSON type excludes it, so a call supplying the body is refused
/// before any request, through the native request and through a member map alike.
#[tokio::test]
async fn a_json_body_outside_the_content_type_enum_is_refused_before_transport() {
    for binding in [native(), mapped(None)] {
        for consumes in [JSON, "Application/JSON"] {
            let api = swagger(false, Some(json!([consumes])), Some(listed(&[TAR])));
            let stage = format!("consumes {consumes:?}");
            conflicted(&stage, &api, &binding, &[&[PARAMETER], &[CONSUMES]]).await;
        }
        let mut api = swagger(false, None, Some(listed(&[TAR])));
        api["consumes"] = json!([JSON]);
        conflicted(
            "entry consumes",
            &api,
            &binding,
            &[&[PARAMETER], &["/consumes"]],
        )
        .await;
        let api = swagger(false, Some(json!(["*/*"])), Some(listed(&[TAR])));
        conflicted("the */* JSON convention", &api, &binding, &[&[PARAMETER]]).await;
        let api = declared(listed(&[TAR, "application/xml"]));
        conflicted(
            "a longer enum",
            &api,
            &binding,
            &[&[PARAMETER], &[CONSUMES]],
        )
        .await;
        for name in ["content-type", "CONTENT-TYPE", "Content-type"] {
            let api = declared(header(name, json!({"enum": [TAR]})));
            let stage = format!("a parameter named {name:?}");
            conflicted(&stage, &api, &binding, &[&[PARAMETER], &[CONSUMES]]).await;
        }
    }
    let api = declared(listed(&[TAR]));
    conflicted("explicit media", &api, &mapped(Some(JSON)), &[&[PARAMETER]]).await;
}

/// Without any `consumes` this preview sends no POST body at all today, so a body beside an
/// enum excluding JSON stays unsent whichever refusal stops it. The reason, and whether a
/// call without a body is sent, are left to the support for this case.
#[tokio::test]
async fn without_consumes_a_body_beside_an_enum_excluding_json_is_never_sent() {
    for content_type in [
        listed(&[TAR]),
        header("CONTENT-TYPE", json!({"enum": [TAR]})),
    ] {
        let api = swagger(false, None, Some(content_type));
        for binding in [native(), mapped(None), mapped(Some(JSON))] {
            let stage = format!("no consumes through {binding}");
            attempt(
                stage,
                request(KIND_20, &api, &binding, None),
                &with_body(&binding),
            )
            .await
            .unsent();
        }
    }
}

/// Controls: no parameter, an enum listing JSON in any position, and a `default` alone,
/// beside another type in the enum or without one, leave the JSON body sent as today with
/// one `Content-Type: application/json`. A default never becomes the field. Side by side,
/// the same type as the enum's only member refuses the body and as a default alone does not.
#[tokio::test]
async fn an_enum_listing_json_or_a_default_alone_leaves_the_body_sent_as_json() {
    for binding in [native(), mapped(None)] {
        let cases = [
            ("no Content-Type parameter", None),
            ("an enum of JSON alone", Some(listed(&[JSON]))),
            ("an enum listing JSON second", Some(listed(&[TAR, JSON]))),
            (
                "an enum listing JSON under another default",
                Some(header(
                    "Content-Type",
                    json!({"enum": [JSON, TAR], "default": TAR}),
                )),
            ),
            ("a default alone", Some(defaulted(TAR))),
        ];
        for (stage, content_type) in cases {
            sent(
                stage,
                &swagger(false, Some(json!([JSON])), content_type),
                &binding,
            )
            .await;
        }
        for content_type in [listed(&[JSON]), defaulted(TAR)] {
            let api = swagger(false, Some(json!(["*/*"])), Some(content_type));
            sent("the */* JSON convention", &api, &binding).await;
        }
    }
    sent(
        "explicit media",
        &declared(listed(&[JSON])),
        &mapped(Some(JSON)),
    )
    .await;
    let declarations: &[&[&str]] = &[&[PARAMETER], &[CONSUMES]];
    conflicted(
        "an enum alone",
        &declared(listed(&[TAR])),
        &native(),
        declarations,
    )
    .await;
    sent(
        "the same default alone",
        &declared(defaulted(TAR)),
        &native(),
    )
    .await;
}

/// The draft does not say whether an enum member spelled in another case, or with a
/// parameter, admits the type the adapter writes. Either answer keeps this: the body is
/// refused before any request, or one request carries it under a `Content-Type` the enum
/// lists, as RFC 9110 compares one. An omitted body is sent without either.
#[tokio::test]
async fn an_enum_member_spelled_otherwise_is_refused_or_sent_only_as_listed() {
    for member in [
        "APPLICATION/JSON",
        "Application/Json",
        "application/json; charset=utf-8",
    ] {
        let api = declared(listed(&[member]));
        for binding in [native(), mapped(None)] {
            let stage = format!("enum [{member:?}] through {binding}");
            let request = || self::request(KIND_20, &api, &binding, None);
            let done = attempt(&stage, request(), &with_body(&binding)).await;
            if done.result.is_ok() {
                let wire = done.one();
                let explain = done.explain();
                let label = wire.header("content-type").unwrap_or_default();
                assert!(same_label(label, member), "{explain}");
                assert_eq!(wire.body.as_deref(), Some(PAYLOAD), "{explain}");
            } else {
                done.refused();
            }
            attempt(format!("{stage} without a body"), request(), OMITTED)
                .await
                .bodyless();
        }
    }
}

/// The effective declaration constrains the field. A Path Item parameter applies unless the
/// operation declares the same name in any case, which replaces it in either direction; a
/// referenced parameter applies as its target; and the operation's `consumes` replaces the
/// entry document's.
#[tokio::test]
async fn the_effective_declaration_constrains_the_field_after_inheritance_and_override() {
    let at_path = |inherited: Value, own: Option<Value>| {
        let mut api = swagger(false, Some(json!([JSON])), own);
        api["paths"][PATH]["parameters"] = json!([inherited]);
        api
    };
    for binding in [native(), mapped(None)] {
        let api = at_path(listed(&[TAR]), None);
        let declarations: &[&[&str]] = &[&[PATH_PARAMETER], &[CONSUMES]];
        conflicted("a Path Item enum", &api, &binding, declarations).await;
        let own = header("content-type", json!({"enum": [JSON]}));
        let api = at_path(listed(&[TAR]), Some(own));
        sent(
            "an operation enum replacing a Path Item one",
            &api,
            &binding,
        )
        .await;
        let own = header("CONTENT-TYPE", json!({"enum": [TAR]}));
        let api = at_path(listed(&[JSON]), Some(own));
        let declarations: &[&[&str]] = &[&[PARAMETER], &[CONSUMES]];
        conflicted(
            "an operation enum replacing a listing one",
            &api,
            &binding,
            declarations,
        )
        .await;

        let reference = json!({"$ref": "#/parameters/ContentType"});
        let mut api = swagger(false, Some(json!([JSON])), Some(reference));
        api["parameters"] = json!({"ContentType": listed(&[TAR])});
        let declarations: &[&[&str]] = &[&["/parameters/ContentType", PARAMETER], &[CONSUMES]];
        conflicted("a referenced enum", &api, &binding, declarations).await;

        let mut api = declared(listed(&[JSON]));
        api["consumes"] = json!([TAR]);
        sent("operation consumes replacing the entry's", &api, &binding).await;
        let mut api = declared(listed(&[TAR]));
        api["consumes"] = json!([TAR]);
        let declarations: &[&[&str]] = &[&[PARAMETER], &[CONSUMES]];
        conflicted(
            "operation consumes replacing a listed entry type",
            &api,
            &binding,
            declarations,
        )
        .await;
    }
}

/// A conflict every call meets is known before input: a required body, through the native
/// request or a member map, and a member map's constant body. Preflight refuses each as the
/// call does, also through a source read once. An optional body taking input may be left
/// out, so preflight leaves it to the call. Controls: a listed type and a default alone are
/// ready, a required body left out keeps its own refusal, and a cancelled preflight ends
/// cancelled.
#[tokio::test]
async fn preflight_refuses_a_conflict_only_when_every_call_meets_it() {
    let control = CancellationToken::new();
    let required = swagger(true, Some(json!([JSON])), Some(listed(&[TAR])));
    let optional = declared(listed(&[TAR]));
    let constant = json!({"path": PATH, "method": "post",
        "input": {"body": {"const": {"text": "t"}}}});
    for (stage, api, binding, input) in [
        ("a required body", &required, native(), with_body(&native())),
        (
            "a required mapped body",
            &required,
            mapped(None),
            with_body(&mapped(None)),
        ),
        ("a constant body", &optional, constant, OMITTED.to_owned()),
    ] {
        let found =
            sdk::checked_preflight(&OpenApi::default(), &request(KIND_20, api, &binding, None))
                .unwrap();
        let Preflight::Refused(predicted) = &found else {
            panic!("{stage}: preflight {found:?}");
        };
        let call = attempt(stage, request(KIND_20, api, &binding, None), &input).await;
        let why = call.conflict(&[&[PARAMETER], &[CONSUMES]]);
        assert_eq!(predicted.code(), why.code(), "{stage}");
        let source = request(KIND_20, api, &binding, None)
            .interface
            .source(sdk::SOURCE)
            .unwrap();
        let prepared = OpenApi::default().prepare_source(source, &control);
        let again = prepared.preflight_details(sdk::BINDING, &control).unwrap();
        assert!(
            matches!(&again, Preflight::Refused(r) if r.code() == why.code()),
            "{stage} through a prepared source: {again:?}"
        );
    }
    for binding in [native(), mapped(None)] {
        attempt(
            "a required body left out",
            request(KIND_20, &required, &binding, None),
            OMITTED,
        )
        .await
        .refused();
        let found = sdk::checked_preflight(
            &OpenApi::default(),
            &request(KIND_20, &optional, &binding, None),
        )
        .unwrap();
        assert!(
            matches!(found, Preflight::Ready),
            "optional {binding}: {found:?}"
        );
    }

    for content_type in [listed(&[JSON]), defaulted(TAR)] {
        let api = swagger(true, Some(json!([JSON])), Some(content_type));
        let request = || self::request(KIND_20, &api, &native(), None);
        let found = sdk::checked_preflight(&OpenApi::default(), &request()).unwrap();
        assert!(matches!(found, Preflight::Ready), "{api}: {found:?}");
        attempt("a required control", request(), &with_body(&native()))
            .await
            .json();
        attempt("a required control left out", request(), OMITTED)
            .await
            .refused_with("body-required-absent");
    }

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    for api in [&required, &optional] {
        let error = OpenApi::default()
            .preflight_details(&request(KIND_20, api, &native(), None), &cancelled)
            .unwrap_err();
        assert_eq!(error.code(), InvocationError::cancelled().code());
    }
}

/// A supplied `Content-Type` value never labels the body, whether it names the written type
/// or another the enum lists, and a required parameter is not satisfied by the written
/// field. Each such call supplying a body is refused before any request, whichever refusal
/// stops it.
#[tokio::test]
async fn a_supplied_or_required_content_type_never_labels_the_body() {
    let optional = declared(listed(&[JSON, TAR]));
    for value in [JSON, TAR] {
        let input = json!({"header": {"Content-Type": value}, "body": {"text": "t"}}).to_string();
        let stage = format!("a supplied {value:?}");
        attempt(stage, request(KIND_20, &optional, &native(), None), &input)
            .await
            .refused();
    }
    let required = declared(header(
        "Content-Type",
        json!({"required": true, "enum": [JSON]}),
    ));
    let supplied = json!({"header": {"Content-Type": JSON}, "body": {"text": "t"}}).to_string();
    for input in [with_body(&native()), supplied] {
        attempt(
            "a required parameter",
            request(KIND_20, &required, &native(), None),
            &input,
        )
        .await
        .refused();
    }
}

/// The conflict is refused before a credential is asked for or used, and its reason shows no
/// credential. A call without a body still needs the credential and carries it. Controls:
/// a listed type asks for the credential, then sends the body with it. A call whose control
/// is already cancelled sends nothing.
#[tokio::test]
async fn security_and_cancellation_hold_around_the_conflict() {
    let credential = json!({"credentials": {ORIGIN: {"Key": KEY}}});
    let conflict = secured(listed(&[TAR]));
    let request =
        |api: &Value, context: Option<&Value>| self::request(KIND_20, api, &native(), context);
    let body = with_body(&native());

    // Whether a conflict comes before the challenge is not asserted: either sends nothing.
    let before = attempt(
        "a conflict without the credential",
        request(&conflict, None),
        &body,
    )
    .await;
    before.unsent();
    let code = before.result.as_ref().err().map(InvocationError::code);
    assert!(
        matches!(code, Some("ERR_REFUSED" | "CONTEXT_REQUIRED")),
        "{}",
        before.explain()
    );
    let keyed = attempt(
        "a conflict with the credential",
        request(&conflict, Some(&credential)),
        &body,
    )
    .await;
    let why = keyed.conflict(&[&[PARAMETER], &[CONSUMES]]);
    assert!(!why.to_string().contains(KEY), "{}", keyed.explain());
    let need = attempt(
        "no body without the credential",
        request(&conflict, None),
        OMITTED,
    )
    .await;
    need.unsent();
    let code = need.result.as_ref().err().map(InvocationError::code);
    assert_eq!(code, Some("CONTEXT_REQUIRED"), "{}", need.explain());
    let bare = attempt(
        "no body with the credential",
        request(&conflict, Some(&credential)),
        OMITTED,
    )
    .await;
    assert_eq!(
        bare.bodyless().header("x-key"),
        Some(KEY),
        "{}",
        bare.explain()
    );

    let listing = secured(listed(&[JSON]));
    let need = attempt(
        "a listed type without the credential",
        request(&listing, None),
        &body,
    )
    .await;
    need.unsent();
    let code = need.result.as_ref().err().map(InvocationError::code);
    assert_eq!(code, Some("CONTEXT_REQUIRED"), "{}", need.explain());
    let done = attempt(
        "a listed type with the credential",
        request(&listing, Some(&credential)),
        &body,
    )
    .await;
    assert_eq!(done.json().header("x-key"), Some(KEY), "{}", done.explain());

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let call = request(&declared(listed(&[JSON])), None);
    let call = provider
        .invoke(call, cancelled)
        .expect("a conforming request is admitted");
    let (_, terminal) = sdk::run(call, &[body.as_str()]).await;
    assert!(seen.borrow().is_empty(), "a cancelled call sent a request");
    let code = terminal.as_ref().err().map(InvocationError::code);
    let expected = InvocationError::cancelled();
    assert_eq!(
        code,
        Some(expected.code()),
        "a cancelled call ended {code:?}"
    );
}

/// A pull reports the target whatever the enum, and offers a binding for an optional body,
/// whose calls without a body are legal. Through the pulled binding, a payload meets the
/// same rule as an authored one, and a call that leaves it out is sent without a body. A
/// required body's target is reported; whether it is offered or omitted is left open.
#[tokio::test]
async fn a_pull_keeps_each_target_and_its_bindings_meet_the_same_rule() {
    let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
    for (stage, required, content_type) in [
        (
            "an optional body beside an excluding enum",
            false,
            listed(&[TAR]),
        ),
        (
            "a required body beside an excluding enum",
            true,
            listed(&[TAR]),
        ),
        (
            "an optional body beside a listing enum",
            false,
            listed(&[JSON]),
        ),
        (
            "an optional body beside a default alone",
            false,
            defaulted(TAR),
        ),
    ] {
        let api = swagger(required, Some(json!([JSON])), Some(content_type.clone()));
        let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &sdk::source_data(&api, None))
            .await
            .unwrap_or_else(|_| panic!("{stage}: the pull completes"));
        assert_eq!(pulled.targets(), 1, "{stage}");
        let key = sdk::binding_for(&pulled.result, PATH, "post");
        if required {
            continue;
        }
        let key = key.unwrap_or_else(|| panic!("{stage}: the POST is offered"));
        let call = || BindingRequest::new(pulled.document.clone(), key.clone());
        let with = attempt(format!("{stage} through {key}"), call(), &payload).await;
        if content_type == listed(&[TAR]) {
            with.conflict(&[&[PARAMETER], &[CONSUMES]]);
        } else {
            with.json();
        }
        attempt(
            format!("{stage} through {key} without a body"),
            call(),
            OMITTED,
        )
        .await
        .bodyless();
    }
}

/// The pull diagnostic for a body whose written type the `Content-Type` enum excludes.
const UNSATISFIABLE: &str = "openbindings.openapi.content-type-unsatisfiable";

/// Whether a report row carries [`UNSATISFIABLE`] in any of its notice lists, under either
/// spelling of a notice's code.
fn unsatisfiable(row: &Value) -> bool {
    row.as_object().into_iter().flatten().any(|(_, notes)| {
        notes
            .as_array()
            .into_iter()
            .flatten()
            .any(|note| note["reasonCode"] == UNSATISFIABLE || note["code"] == UNSATISFIABLE)
    })
}

/// The row for `binding` in the report's `field` list.
fn row<'a>(result: &'a Value, field: &str, binding: &str) -> &'a Value {
    result["report"][field]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["binding"] == binding)
        .unwrap_or_else(|| panic!("{binding} is not in {field}: {result}"))
}

/// An optional JSON body beside an enum of tar alone stays discoverable: a fresh pull
/// proposes its binding and warns that the `Content-Type` the body is written with is
/// outside the enum, and a pull over the document holding that addition warns again of the
/// bound target. Controls warn in neither: an enum listing JSON, and a tar default alone.
#[tokio::test]
async fn a_pull_warns_of_a_content_type_enum_the_written_json_body_cannot_satisfy() {
    for (stage, content_type, warned) in [
        ("an enum of tar alone", listed(&[TAR]), true),
        ("an enum of JSON alone", listed(&[JSON]), false),
        ("a tar default alone", defaulted(TAR), false),
    ] {
        let api = declared(content_type);
        let fresh = sdk::pull_new(&OpenApi::default(), KIND_20, &sdk::source_data(&api, None))
            .await
            .unwrap_or_else(|_| panic!("{stage}: the pull completes"));
        let key = sdk::binding_for(&fresh.result, PATH, "post")
            .unwrap_or_else(|| panic!("{stage}: the POST is proposed"));
        let first = sdk::result_json(&fresh.result);
        let added = row(&first, "added", &key);
        assert_eq!(unsatisfiable(added), warned, "{stage}, fresh: {added}");

        let again = sdk::pull_document(&OpenApi::default(), fresh.document, sdk::SOURCE)
            .await
            .unwrap_or_else(|_| panic!("{stage}: the second pull completes"));
        let second = sdk::result_json(&again.result);
        let bound = row(&second, "existing", &key);
        assert_eq!(
            unsatisfiable(bound),
            warned,
            "{stage}, after the addition: {bound}"
        );
    }
}

/// An explicit `media` keeps the rules around it. A declared non-JSON alternative stays
/// unimplemented even where the enum lists it, a required body under several types still
/// needs `media`, and a type the declaration does not admit stays unmatched. JSON named
/// explicitly among them is still written, so the enum still excludes it.
#[tokio::test]
async fn explicit_media_keeps_its_refusals_and_meets_the_enum() {
    let mixed = swagger(true, Some(json!([JSON, TAR])), Some(listed(&[TAR])));
    let body = with_body(&mapped(None));
    let call = |api: &Value, media: Option<&str>| request(KIND_20, api, &mapped(media), None);
    attempt("a tar media", call(&mixed, Some(TAR)), &body)
        .await
        .refused_with("swagger-profile-unimplemented");
    attempt("no media", call(&mixed, None), &body)
        .await
        .refused_with("request-media-unchosen");
    attempt("a json media", call(&mixed, Some(JSON)), &body)
        .await
        .conflict(&[&[PARAMETER], &[CONSUMES]]);
    let only_json = swagger(true, Some(json!([JSON])), Some(listed(&[TAR, JSON])));
    attempt(
        "an undeclared tar media",
        call(&only_json, Some(TAR)),
        &body,
    )
    .await
    .refused_with("media-unmatched");
}

/// OpenAPI 3.x ignores a `Content-Type` header parameter (OAS 3.x, OA31-032), so its enum
/// constrains nothing: the body is sent under its media type, and a call without one is
/// sent without either. Preflight is ready.
#[tokio::test]
async fn openapi_3_ignores_a_content_type_parameter_and_sends_its_media() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let api = json!({
            "openapi": version,
            "info": {"title": "Notes", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "paths": {PATH: {"post": {
                "parameters": [{"name": "Content-Type", "in": "header",
                    "schema": {"type": "string", "enum": [TAR]}}],
                "requestBody": {"content": {JSON: {"schema": {"type": "object"}}}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let found =
            sdk::checked_preflight(&OpenApi::default(), &request(kind, &api, &native(), None))
                .unwrap();
        assert!(matches!(found, Preflight::Ready), "{version}: {found:?}");
        for binding in [native(), mapped(None)] {
            let request = || self::request(kind, &api, &binding, None);
            let stage = format!("{version} through {binding}");
            attempt(&stage, request(), &with_body(&binding))
                .await
                .json();
            attempt(format!("{stage} without a body"), request(), OMITTED)
                .await
                .bodyless();
        }
    }
}

/// The client used directly, pinned at its reference revision, still writes the declared
/// JSON type for a body beside an excluding enum: the rule is the adapter's, before the
/// client is asked to prepare anything.
#[test]
fn the_client_used_directly_still_writes_the_declared_json_type() {
    let text = declared(listed(&[TAR])).to_string();
    let document =
        dynamic_openapi_client::Document::parse(text.as_bytes(), None, Default::default()).unwrap();
    let prepared = document
        .operations()
        .next()
        .unwrap()
        .request()
        .json(&json!({"text": "t"}))
        .prepare()
        .unwrap();
    let labels: Vec<String> = prepared
        .headers()
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("content-type"))
        .map(|h| String::from_utf8(h.value().to_vec()).unwrap())
        .collect();
    assert_eq!(labels, [JSON]);
}
