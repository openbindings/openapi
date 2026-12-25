//! Swagger 2.0 `Content-Type` header parameters beside a body whose field the adapter writes.
//! That field satisfies the parameter, a required one included, and must respect its
//! constraints; the parameter never chooses a format (OA20-031). An `enum` is such a
//! constraint, whose entries compare as media types; a `default` alone is not, and never
//! supplies the field. A body whose elected JSON type the `enum` does not list, under a
//! declared `consumes`, the `*/*` JSON convention or an explicit `media`, is refused before
//! any request, and the reason names both types and the declarations. The same binding still
//! sends a call that leaves an optional body out. A value a call gives, natively, through a
//! member map or as a constant, must name the type the body is sent with, and one field is
//! sent; without a body it is sent as any header's is, and a required parameter needs one.
//! Controls keep a listed type, a default alone, the effective declaration after inheritance
//! and override, OpenAPI 3.x, which ignores the parameter, a pull that keeps every target,
//! the client used directly, and the refusals, security and cancellation around the rule.
//! Preflight refuses only a conflict every call meets. A pull leaves the parameter to the
//! body and keeps an authored slot for review. Every call drives a real provider over the
//! recording host, so what would reach the wire is observed and nothing leaves the process.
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
        let labels = wire.headers.iter().filter(|(n, _)| n == "content-type");
        assert_eq!(labels.count(), 1, "{explain}");
        assert_eq!(wire.header("content-type"), Some(JSON), "{explain}");
        assert_eq!(wire.body.as_deref(), Some(PAYLOAD), "{explain}");
        wire
    }
    /// That one request carried no content and the `Content-Type` a call gave, once.
    fn typed(&self, given: &str) {
        let wire = self.one();
        let explain = self.explain();
        let sent: Vec<_> = (wire.headers.iter())
            .filter(|(name, _)| name == "content-type")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(sent, [given], "{explain}");
        assert!(wire.body.as_deref().is_none_or(str::is_empty), "{explain}");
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

/// Without any `consumes` a body goes as JSON (OA20-048), so one beside an enum excluding
/// JSON is refused, and a call without it is sent.
#[tokio::test]
async fn without_consumes_a_body_beside_an_enum_excluding_json_is_never_sent() {
    for content_type in [
        listed(&[TAR]),
        header("CONTENT-TYPE", json!({"enum": [TAR]})),
    ] {
        let api = swagger(false, None, Some(content_type));
        for binding in [native(), mapped(None), mapped(Some(JSON))] {
            let stage = format!("no consumes through {binding}");
            conflicted(&stage, &api, &binding, &[&[PARAMETER]]).await;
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

/// An entry naming the written type in another case, or with a `charset` a JSON type does not
/// need, lists it (OA20-031, OA31-034, OA31-035).
#[tokio::test]
async fn an_enum_member_spelled_otherwise_lists_the_same_type() {
    for member in [
        "APPLICATION/JSON",
        "Application/Json",
        "application/json; charset=utf-8",
    ] {
        let api = declared(listed(&[member]));
        for binding in [native(), mapped(None)] {
            sent(
                &format!("enum [{member:?}] through {binding}"),
                &api,
                &binding,
            )
            .await;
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

/// A supplied value naming the written type goes with it in one field. Another, listed or
/// not, never relabels the body and is refused before any request (OA20-031).
#[tokio::test]
async fn a_supplied_content_type_must_name_the_type_of_the_body() {
    let api = declared(listed(&[JSON, TAR]));
    let call = || request(KIND_20, &api, &native(), None);
    for value in [JSON, "Application/JSON; charset=utf-8"] {
        attempt(
            format!("a supplied {value:?}"),
            call(),
            &supplying("Content-Type", json!(value), true),
        )
        .await
        .json();
    }
    let done = attempt(
        "a supplied type of no body here",
        call(),
        &supplying("Content-Type", json!(TAR), true),
    )
    .await;
    done.refused_with(UNSENDABLE);
    let said = done.refused().to_string();
    for part in [JSON, "The parameter does not choose that type"] {
        assert!(said.contains(part), "{said}");
    }
    assert_eq!(done.refused().remedy().target(), "/header/Content-Type");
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

/// An explicit `media` keeps the rules around it. A type the enum lists takes only a value
/// it can carry, and a type the declaration does not admit stays unmatched. JSON is written
/// among several types, named or not, so the enum still excludes it.
#[tokio::test]
async fn explicit_media_keeps_its_refusals_and_meets_the_enum() {
    let mixed = swagger(true, Some(json!([JSON, TAR])), Some(listed(&[TAR])));
    let body = with_body(&mapped(None));
    let call = |api: &Value, media: Option<&str>| request(KIND_20, api, &mapped(media), None);
    attempt("a tar media", call(&mixed, Some(TAR)), &body)
        .await
        .refused_with("body-unsendable");
    attempt("no media", call(&mixed, None), &body)
        .await
        .conflict(&[&[PARAMETER], &[CONSUMES]]);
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

/// The refusal of a value given for the `Content-Type` header parameter.
const UNSENDABLE: &str = "parameter-unsendable";
/// The refusal of a call that gives a required one no value and sends no body.
const ABSENT: &str = "parameter-required-absent";
/// The rule a pull cites for leaving the parameter to the body.
const RULE: &str = "OA20-031";

/// Native input giving the header `name` the value `value`, beside [`PAYLOAD`] when `body`.
fn supplying(name: &str, value: Value, body: bool) -> String {
    let mut input = json!({"header": {name: value}});
    if body {
        input["body"] = json!({"text": "t"});
    }
    input.to_string()
}

/// Present values for the parameter: the type the adapter writes, another, a zero-length one, and the null, empty array, empty object and array of null that RFC 6570
/// would leave undefined. A present null supplies JSON null and an empty array is one empty
/// value (openapi-2.0 §4.1, §5), so none of them is an omission.
fn present_values() -> [Value; 7] {
    [
        json!(JSON),
        json!(TAR),
        json!(""),
        Value::Null,
        json!([]),
        json!({}),
        json!([null]),
    ]
}

/// The refusal of a present value that is not the type of the body. A value that is no string,
/// number or boolean is refused first, as for every Swagger 2.0 header parameter (OA20-023).
fn refusal(value: &Value) -> &'static str {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => "parameter-value-unsendable",
        _ => UNSENDABLE,
    }
}

/// How a call without a body treats `value` as any header parameter's: what the same call
/// does with a parameter of another name.
async fn ordinary(value: &Value) -> Option<String> {
    let mut api = declared(listed(&[JSON]));
    api["paths"][PATH]["post"]["parameters"][1] = header("X-Trace", json!({}));
    let input = supplying("X-Trace", value.clone(), false);
    let done = attempt("X-Trace", request(KIND_20, &api, &native(), None), &input).await;
    done.result.is_ok().then(|| {
        let sent = done.bodyless().header("x-trace");
        sent.unwrap_or_default().to_owned()
    })
}

/// A present value goes with a body only when it names the body's type, and without a body
/// as any header parameter's value does, whatever the case of the declaration and the key
/// and whether an `enum` lists it. A member left out leaves the body's field alone.
#[tokio::test]
async fn a_supplied_content_type_is_sent_once_or_refused() {
    for name in ["Content-Type", "content-type", "CONTENT-TYPE"] {
        for members in [json!({}), json!({"enum": [JSON, TAR]})] {
            let api = declared(header(name, members.clone()));
            let call = || request(KIND_20, &api, &native(), None);
            for key in ["Content-Type", "content-type", "cONTENT-tYPE"] {
                for value in present_values() {
                    let stage = format!("{name} {members} given {key}: {value}");
                    let input = supplying(key, value.clone(), true);
                    let done = attempt(format!("{stage} with a body"), call(), &input).await;
                    if value == JSON {
                        done.json();
                    } else {
                        done.refused_with(refusal(&value));
                    }
                    let input = supplying(key, value.clone(), false);
                    let done = attempt(format!("{stage} without a body"), call(), &input).await;
                    match ordinary(&value).await {
                        Some(sent) => done.typed(&sent),
                        None => done.refused_with("parameter-value-unsendable"),
                    }
                }
            }
            let stage = format!("{name} {members} left out");
            attempt(&stage, call(), &with_body(&native())).await.json();
            attempt(
                format!("{stage} with an empty header object"),
                call(),
                r#"{"header":{}}"#,
            )
            .await
            .bodyless();
            attempt(format!("{stage} without a body"), call(), OMITTED)
                .await
                .bodyless();
        }
    }
}

/// A member map placing an input member as the header follows the same rule. Preflight
/// cannot know what a call gives it, so it is ready.
#[tokio::test]
async fn a_mapped_content_type_header_names_the_type_of_the_body() {
    let api = declared(listed(&[JSON]));
    for slot in ["Content-Type", "content-TYPE"] {
        let binding = json!({"path": PATH, "method": "post",
            "input": {"header": {slot: "ct"}, "body": "payload"}});
        let call = || request(KIND_20, &api, &binding, None);
        let found = sdk::checked_preflight(&OpenApi::default(), &call()).unwrap();
        assert!(matches!(found, Preflight::Ready), "{slot}: {found:?}");
        for value in present_values() {
            let input = json!({"ct": value.clone(), "payload": {"text": "t"}});
            let done = attempt(format!("{slot} given {input}"), call(), &input.to_string()).await;
            if value == JSON {
                done.json();
            } else {
                done.refused_with(refusal(&value));
            }
        }
        let given = json!({"ct": JSON}).to_string();
        attempt(format!("{slot} and no body"), call(), &given)
            .await
            .typed(JSON);
        let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
        attempt(format!("{slot} left out"), call(), &payload)
            .await
            .json();
        attempt(format!("{slot} and the body left out"), call(), OMITTED)
            .await
            .bodyless();
    }
}

/// A member map's constant for the header is in every call. One naming the body's type goes
/// with and without a body. Preflight refuses another where every call sends a body.
#[tokio::test]
async fn a_constant_content_type_header_is_refused_where_a_body_contradicts_it() {
    for body_required in [false, true] {
        let api = swagger(
            body_required,
            Some(json!([JSON])),
            Some(listed(&[JSON, TAR])),
        );
        for (value, same) in [(JSON, true), (TAR, false)] {
            let binding = json!({"path": PATH, "method": "post",
                "input": {"header": {"Content-Type": {"const": value}}, "body": "payload"}});
            let stage = format!("constant {value}, body required {body_required}");
            let call = || request(KIND_20, &api, &binding, None);
            let found = sdk::checked_preflight(&OpenApi::default(), &call()).unwrap();
            match &found {
                Preflight::Ready => assert!(same || !body_required, "{stage}"),
                Preflight::Refused(why) => {
                    assert!(!same && body_required, "{stage}: {why}");
                    assert_eq!(why.code(), UNSENDABLE, "{stage}");
                    let remedy = why.remedy();
                    assert_eq!(remedy.target(), "/input/header/Content-Type", "{stage}");
                }
                other => panic!("{stage}: {other:?}"),
            }
            let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
            let done = attempt(&stage, call(), &payload).await;
            if same {
                done.json();
            } else {
                done.refused_with(UNSENDABLE);
            }
            if !body_required {
                attempt(format!("{stage} without a body"), call(), OMITTED)
                    .await
                    .typed(value);
            }
        }
    }
}

/// A present body is never an omission, however little it holds: JSON null, an empty string
/// and an empty object each go with the generated field and meet the enum, while a body left
/// out goes with neither field nor content.
#[tokio::test]
async fn an_empty_present_body_gets_the_generated_field_and_an_omitted_one_none() {
    let listing = declared(listed(&[JSON]));
    let excluding = declared(listed(&[TAR]));
    for (value, written) in [
        (Value::Null, "null"),
        (json!(""), r#""""#),
        (json!({}), "{}"),
    ] {
        let input = json!({"body": value}).to_string();
        let done = attempt(
            format!("a listing enum with {input}"),
            request(KIND_20, &listing, &native(), None),
            &input,
        )
        .await;
        let wire = done.one();
        assert_eq!(
            wire.header("content-type"),
            Some(JSON),
            "{}",
            done.explain()
        );
        assert_eq!(wire.body.as_deref(), Some(written), "{}", done.explain());
        attempt(
            format!("an excluding enum with {input}"),
            request(KIND_20, &excluding, &native(), None),
            &input,
        )
        .await
        .conflict(&[&[PARAMETER], &[CONSUMES]]);
    }
    for api in [&listing, &excluding] {
        attempt(
            "a body left out",
            request(KIND_20, api, &native(), None),
            OMITTED,
        )
        .await
        .bodyless();
    }
}

/// The body's field fills a required parameter, so only a call without a body has to give a
/// value. A pull offers the target, and the parameter as an optional member only where the
/// body can be left out.
#[tokio::test]
async fn a_required_content_type_parameter_is_filled_by_the_body() {
    for name in ["Content-Type", "content-type"] {
        let required = header(name, json!({"required": true, "enum": [JSON]}));
        for body_required in [false, true] {
            let api = swagger(body_required, Some(json!([JSON])), Some(required.clone()));
            let stage = format!("{name}, body required {body_required}");
            let call = || request(KIND_20, &api, &native(), None);
            let found = sdk::checked_preflight(&OpenApi::default(), &call()).unwrap();
            assert!(matches!(found, Preflight::Ready), "{stage}: {found:?}");
            for input in [with_body(&native()), supplying(name, json!(JSON), true)] {
                attempt(format!("{stage} with {input}"), call(), &input)
                    .await
                    .json();
            }
            if !body_required {
                let done = attempt(format!("{stage} with nothing"), call(), OMITTED).await;
                done.refused_with(ABSENT);
                let said = done.refused().to_string();
                assert!(said.contains("Give it a value"), "{said}");
                attempt(
                    format!("{stage} without a body"),
                    call(),
                    &supplying(name, json!(JSON), false),
                )
                .await
                .typed(JSON);
            }
            let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &sdk::source_data(&api, None))
                .await
                .unwrap_or_else(|_| panic!("{stage}: the pull completes"));
            let key = sdk::binding_for(&pulled.result, PATH, "post")
                .unwrap_or_else(|| panic!("{stage}: the POST is proposed"));
            let result = sdk::result_json(&pulled.result);
            let additions = result["additions"].to_string().to_ascii_lowercase();
            assert_eq!(
                additions.contains("content-type"),
                !body_required,
                "{stage}: {additions}"
            );
            let call = || BindingRequest::new(pulled.document.clone(), key.clone());
            let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
            attempt(format!("{stage} through {key}"), call(), &payload)
                .await
                .json();
            if !body_required {
                let given = json!({name: JSON}).to_string();
                attempt(format!("{stage} through {key}, no body"), call(), &given)
                    .await
                    .typed(JSON);
            }
            let again = sdk::pull_document(&OpenApi::default(), pulled.document, sdk::SOURCE)
                .await
                .unwrap_or_else(|_| panic!("{stage}: the second pull completes"));
            let second = sdk::result_json(&again.result);
            let existing = row(&second, "existing", &key);
            assert_eq!(existing["status"], "current", "{stage}: {second}");
        }
    }
}

/// An operation without a body offers the parameter as any other header.
#[tokio::test]
async fn without_a_declared_body_the_parameter_is_an_ordinary_header() {
    let mut api = swagger(false, None, Some(header("Content-Type", json!({}))));
    let parameters = api["paths"][PATH]["post"]["parameters"]
        .as_array_mut()
        .unwrap();
    parameters.remove(0);
    let fresh = sdk::pull_new(&OpenApi::default(), KIND_20, &sdk::source_data(&api, None))
        .await
        .unwrap_or_else(|_| panic!("the pull completes"));
    let key = sdk::binding_for(&fresh.result, PATH, "post").unwrap();
    let first = sdk::result_json(&fresh.result);
    assert!(!drops_content_type(row(&first, "added", &key)), "{first}");
    let call = || BindingRequest::new(fresh.document.clone(), key.clone());
    let given = json!({"Content-Type": TAR}).to_string();
    attempt("given", call(), &given).await.typed(TAR);
    attempt("left out", call(), OMITTED).await.bodyless();
}

/// Whether a report row discloses that the input leaves the `Content-Type` header parameter
/// out under [`RULE`], under either spelling of a notice's code.
fn drops_content_type(row: &Value) -> bool {
    let code = "openbindings.openapi.parameter-not-sendable";
    row.as_object().into_iter().flatten().any(|(_, notes)| {
        notes.as_array().into_iter().flatten().any(|note| {
            (note["reasonCode"] == code || note["code"] == code)
                && note["details"]["in"] == "header"
                && note["details"]["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case("content-type"))
                && note["details"]["rule"] == RULE
        })
    })
}

/// A pull proposes no input member or slot for the parameter, whatever it declares, and says
/// it left the parameter out in the added row and again in the bound row of the next pull.
/// The proposed binding sends a body with the generated field, and no body without one.
#[tokio::test]
async fn a_pull_leaves_the_content_type_parameter_out_and_says_so_each_time() {
    for content_type in [
        listed(&[JSON]),
        header("content-type", json!({})),
        defaulted(TAR),
    ] {
        let stage = content_type.to_string();
        let api = declared(content_type);
        let fresh = sdk::pull_new(&OpenApi::default(), KIND_20, &sdk::source_data(&api, None))
            .await
            .unwrap_or_else(|_| panic!("{stage}: the pull completes"));
        let key = sdk::binding_for(&fresh.result, PATH, "post")
            .unwrap_or_else(|| panic!("{stage}: the POST is proposed"));
        let first = sdk::result_json(&fresh.result);
        let additions = first["additions"].to_string().to_ascii_lowercase();
        assert!(!additions.contains("content-type"), "{stage}: {additions}");
        assert!(
            drops_content_type(row(&first, "added", &key)),
            "{stage}, fresh: {first}"
        );
        let again = sdk::pull_document(&OpenApi::default(), fresh.document.clone(), sdk::SOURCE)
            .await
            .unwrap_or_else(|_| panic!("{stage}: the second pull completes"));
        let second = sdk::result_json(&again.result);
        assert!(
            drops_content_type(row(&second, "existing", &key)),
            "{stage}, again: {second}"
        );
        let call = || BindingRequest::new(fresh.document.clone(), key.clone());
        let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
        attempt(format!("{stage} through {key}"), call(), &payload)
            .await
            .json();
        attempt(
            format!("{stage} through {key} without a body"),
            call(),
            OMITTED,
        )
        .await
        .bodyless();
    }
}

/// An authored member map slot for the parameter is the author's to remove: each pull keeps
/// the binding bound and reports the parameter left out again. The slot takes the type of the
/// body and refuses null, and a call leaving it out is sent.
#[tokio::test]
async fn an_authored_content_type_slot_is_kept_for_review_and_reported_on_every_pull() {
    let api = declared(listed(&[JSON]));
    for member in ["Content-Type", "ct"] {
        let authored = json!({"path": PATH, "method": "post",
            "input": {"header": {"Content-Type": member}, "body": "payload"}});
        let mut document = request(KIND_20, &api, &authored, None).interface;
        for round in 1..=2 {
            let stage = format!("slot {member:?}, pull {round}");
            let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
                .await
                .unwrap_or_else(|_| panic!("{stage}: the pull completes"));
            let result = sdk::result_json(&pulled.result);
            assert!(
                drops_content_type(row(&result, "existing", sdk::BINDING)),
                "{stage}: {result}"
            );
            document = pulled.document;
            let call = || BindingRequest::new(document.clone(), sdk::BINDING);
            for value in [json!(JSON), Value::Null] {
                let given = json!({member: value, "payload": {"text": "t"}}).to_string();
                let done = attempt(format!("{stage} given {value}"), call(), &given).await;
                if value == JSON {
                    done.json();
                } else {
                    done.refused_with(refusal(&value));
                }
            }
            let payload = format!(r#"{{"payload":{PAYLOAD}}}"#);
            attempt(format!("{stage} left out"), call(), &payload)
                .await
                .json();
        }
    }
}

/// A slot left from a pull before the rule, `header.Content-Type: "Content-Type"`, reads like
/// one pull writes, but once the source withdraws the optional parameter no profile entry
/// marks it. It is still the author's: no pull, first or repeated, takes the binding for
/// current, and any change it proposes is held as dangerous for review.
#[tokio::test]
async fn a_withdrawn_content_type_slot_is_reviewed_on_every_pull() {
    let api = swagger(false, Some(json!([JSON])), None);
    for slot in ["Content-Type", "content-type"] {
        for input in [
            json!({"header": {slot: slot}, "body": "payload"}),
            json!({"header": {slot: slot}}),
        ] {
            let held = json!({"path": PATH, "method": "post", "input": input});
            let mut document = request(KIND_20, &api, &held, None).interface;
            for round in 1..=3 {
                let stage = format!("{input}, pull {round}");
                let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
                    .await
                    .unwrap_or_else(|_| panic!("{stage}: the pull completes"));
                let result = sdk::result_json(&pulled.result);
                let existing = row(&result, "existing", sdk::BINDING);
                assert_ne!(existing["status"], "current", "{stage}: {result}");
                if existing["status"] == "stale" {
                    assert_eq!(existing["change"], "dangerous", "{stage}: {result}");
                }
                document = pulled.document;
            }
        }
    }
}

/// A credential the description places in `Content-Type` makes only its own alternative
/// unusable: the other is chosen, preflight is ready, and the generated field is the one
/// `Content-Type` sent. Alone, that alternative sends nothing.
#[tokio::test]
async fn a_content_type_credential_leaves_the_other_alternative_usable() {
    let mut api = declared(listed(&[JSON]));
    api["securityDefinitions"] = json!({
        "Typed": {"type": "apiKey", "name": "Content-Type", "in": "header"},
        "Key": {"type": "apiKey", "name": "X-Key", "in": "header"}
    });
    api["security"] = json!([{"Typed": []}, {"Key": []}]);
    let credential = json!({"credentials": {ORIGIN: {"Key": KEY}}});
    let call = |api: &Value| request(KIND_20, api, &native(), Some(&credential));
    let found = sdk::checked_preflight(&OpenApi::default(), &call(&api)).unwrap();
    assert!(matches!(found, Preflight::Ready), "{found:?}");
    let done = attempt("the other alternative", call(&api), &with_body(&native())).await;
    let wire = done.json();
    assert_eq!(wire.header("x-key"), Some(KEY), "{}", done.explain());
    let labels = wire.headers.iter().filter(|(n, _)| n == "content-type");
    assert_eq!(labels.count(), 1, "{}", done.explain());
    let bare = attempt("the other alternative without a body", call(&api), OMITTED).await;
    assert_eq!(
        bare.bodyless().header("x-key"),
        Some(KEY),
        "{}",
        bare.explain()
    );
    let mut only = api.clone();
    only["security"] = json!([{"Typed": []}]);
    attempt("that alternative alone", call(&only), &with_body(&native()))
        .await
        .unsent();
}

/// Controls the rule leaves alone: another Swagger header parameter beside it still takes a
/// value with or without a body, and under OpenAPI 3.x, which ignores a `Content-Type` header
/// parameter (OA31-032), a required one leaves the target ready and its media sent.
#[tokio::test]
async fn other_headers_and_openapi_3_are_unaffected() {
    let mut api = declared(listed(&[JSON]));
    api["paths"][PATH]["post"]["parameters"]
        .as_array_mut()
        .unwrap()
        .push(header("X-Trace", json!({})));
    for body in [true, false] {
        let input = supplying("X-Trace", json!("t1"), body);
        let done = attempt(
            format!("X-Trace, body {body}"),
            request(KIND_20, &api, &native(), None),
            &input,
        )
        .await;
        let wire = if body { done.json() } else { done.bodyless() };
        assert_eq!(wire.header("x-trace"), Some("t1"), "{}", done.explain());
    }
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let api = json!({
            "openapi": version,
            "info": {"title": "Notes", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "paths": {PATH: {"post": {
                "parameters": [{"name": "Content-Type", "in": "header", "required": true,
                    "schema": {"type": "string", "enum": [TAR]}}],
                "requestBody": {"content": {JSON: {"schema": {"type": "object"}}}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let call = || request(kind, &api, &native(), None);
        let found = sdk::checked_preflight(&OpenApi::default(), &call()).unwrap();
        assert!(matches!(found, Preflight::Ready), "{version}: {found:?}");
        attempt(format!("{version} required"), call(), &with_body(&native()))
            .await
            .json();
        attempt(
            format!("{version} required without a body"),
            call(),
            OMITTED,
        )
        .await
        .bodyless();
    }
}
