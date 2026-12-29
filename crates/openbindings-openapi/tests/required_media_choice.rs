//! A required request body whose election the binding's `media`, naming none, leaves
//! undecided refuses every call before context: an omitted body as absent and a supplied
//! one as `request-media-unchosen`, class `CannotBeSent`. The preflight predicts that
//! refusal, with the supplied body's reason, instead of Ready or a server or credential
//! challenge no call reaches, in Swagger 2.0 and OpenAPI 3.0, 3.1 and 3.2. That includes
//! mixed keys and forms that admit no object, which the call refuses the same way first;
//! the prediction is the call's first obstruction, not a promise that naming a `media`
//! alone lets the call go on. Nothing else changes: a named `media` and an optional body
//! keep their prediction and are sent; unusable declarations and media the client cannot
//! read keep theirs; so do an earlier refusal and a cancelled preflight. Every transport is
//! the in-process recording host, a refused call and a preflight send nothing, and no
//! credential is real.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, InvocationError,
};
use openbindings_openapi::{
    KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Preflight, Refusal, RefusalClass,
};
use serde_json_compat::{Map, Value, json};
use wire::{Seen, Wire, host};

const ORIGIN: &str = "https://choice.example.test";
const HOST: &str = "choice.example.test";
const OTHER: &str = "https://other.example.test";
const REFUSED: &str = "ERR_REFUSED";
const UNCHOSEN: &str = "request-media-unchosen";
const UNSENDABLE: &str = "body-unsendable";
const ORIGIN_INVALID: &str = "credentials-origin-invalid";
const MERGE: &str = "application/merge-patch+json";
/// Two JSON types, neither elected without `media` under POST or PUT (OA31-033; Swagger 2.0
/// section 5).
const JSON_ALTERNATIVES: &[&str] = &["application/json-patch+json", MERGE];
const BINARY_OR_TEXT: &[&str] = &["application/octet-stream", "text/plain"];
const IMAGE_RANGE: &[&str] = &["image/*"];
/// The one key, elected without `media`.
const ELECTED: &[&str] = &["application/json"];
/// Keys repeating one media type, which make the declaration unusable (OA31-035).
const REPEATED: &[&str] = &["application/json", "Application/JSON"];
/// A `*` inside a token, a media type the client cannot read.
const STAR: &[&str] = &["application/x*y"];
/// A legitimate format beside a key the client cannot parse, read or send.
const MIXED: &[&[&str]] = &[
    &["image/*", "not a media type"],
    &["application/octet-stream", "application/x*y"],
    SEQUENTIAL_BESIDE,
    &["application/octet-stream", "text/plain; charset=iso-8859-1"],
];
/// Binary beside `multipart/mixed`, which only the 3.2 kind sends. The binary key is not
/// elected for that: every declared key counts (OA32-021, OA32-042).
const SEQUENTIAL_BESIDE: &[&str] = &["application/octet-stream", "multipart/mixed"];
/// Two forms, given a schema that admits no object by [`non_object_forms`].
const FORMS: &[&str] = &["application/x-www-form-urlencoded", "multipart/form-data"];

/// Each supported kind, with the version its descriptions state.
const EDITIONS: [(&str, &str); 4] = [
    (KIND_20, "2.0"),
    (KIND_30, "3.0.4"),
    (KIND_31, "3.1.2"),
    (KIND_32, "3.2.0"),
];
/// Each method, with whether the binding maps its input.
const SHAPES: [(&str, bool); 4] = [
    ("post", false),
    ("post", true),
    ("put", false),
    ("put", true),
];

/// What a call asks for when nothing refuses first.
#[derive(Clone, Copy, Debug)]
enum Ask {
    Nothing,
    Server,
    Credential,
}

/// What a description of `version` can ask for: Swagger 2.0 derives its one server.
fn asks(version: &str) -> &'static [Ask] {
    if version == "2.0" {
        &[Ask::Nothing, Ask::Credential]
    } else {
        &[Ask::Nothing, Ask::Server, Ask::Credential]
    }
}

/// The context that answers `ask`.
fn answer(ask: Ask) -> Option<Value> {
    match ask {
        Ask::Nothing => None,
        Ask::Server => Some(json!({"server": {"url": ORIGIN}})),
        Ask::Credential => Some(json!({"credentials": {ORIGIN: {"Key": "abc"}}})),
    }
}

/// What a preflight predicts for a call that goes on to ask for `ask`.
fn prediction(ask: Ask) -> Flight {
    match ask {
        Ask::Nothing => Flight::Ready,
        Ask::Server | Ask::Credential => Flight::Challenge,
    }
}

/// Declarations that leave the format to the binding's `media`. Swagger 2.0 sends JSON only.
fn open_choices(version: &str) -> &'static [&'static [&'static str]] {
    if version == "2.0" {
        &[JSON_ALTERNATIVES]
    } else {
        &[JSON_ALTERNATIVES, BINARY_OR_TEXT, IMAGE_RANGE]
    }
}

/// The `method` at `/items` of a description in `version`, whose body is declared under
/// `keys`, `required` or not, and whose call asks for `ask` unless refused first.
fn description(version: &str, method: &str, keys: &[&str], required: bool, ask: Ask) -> Value {
    let responses = json!({"204": {"description": "done"}});
    let scheme = json!({"Key": {"type": "apiKey", "in": "header", "name": "X-Key"}});
    let mut api = if version == "2.0" {
        let body = json!({"name": "body", "in": "body", "required": required, "schema": {}});
        json!({
            "swagger": "2.0",
            "info": {"title": "Choice", "version": "1"},
            "host": HOST,
            "schemes": ["https"],
            "securityDefinitions": scheme,
            "paths": {"/items": {method: {
                "consumes": keys,
                "parameters": [body],
                "responses": responses
            }}}
        })
    } else {
        let content: Map<String, Value> =
            keys.iter().map(|k| ((*k).to_owned(), json!({}))).collect();
        json!({
            "openapi": version,
            "info": {"title": "Choice", "version": "1"},
            "servers": [{"url": ORIGIN}],
            "components": {"securitySchemes": scheme},
            "paths": {"/items": {method: {
                "requestBody": {"required": required, "content": content},
                "responses": responses
            }}}
        })
    };
    match ask {
        Ask::Nothing => {}
        Ask::Server => api["servers"] = json!([{"url": ORIGIN}, {"url": OTHER}]),
        Ask::Credential => api["security"] = json!([{"Key": []}]),
    }
    api
}

/// A required POST body under [`FORMS`] in 3.x `version`, each form's schema a string,
/// which admits no object (OA31-073).
fn non_object_forms(version: &str, ask: Ask) -> Value {
    let mut api = description(version, "post", FORMS, true, ask);
    let content = &mut api["paths"]["/items"]["post"]["requestBody"]["content"];
    for &key in FORMS {
        content[key] = json!({"schema": {"type": "string"}});
    }
    api
}

/// One binding of the `/items` target of a description, in the kind of its edition.
struct Target {
    kind: &'static str,
    api: Value,
    binding: Value,
    mapped: bool,
}

/// The binding of `method` at `/items` of `api`, taking the native request or, `mapped`, a
/// member map placing `payload` as the body, and naming `media` when given.
fn bind(kind: &'static str, api: Value, method: &str, mapped: bool, media: Option<&str>) -> Target {
    let mut binding = json!({"path": "/items", "method": method});
    if mapped {
        binding["input"] = json!({"body": "payload"});
    }
    if let Some(media) = media {
        binding["media"] = json!(media);
    }
    Target {
        kind,
        api,
        binding,
        mapped,
    }
}

impl Target {
    fn request(&self, context: Option<&Value>) -> BindingRequest {
        let data = sdk::source_data(&self.api, None);
        sdk::request(self.kind, &data, &self.binding, context)
    }
    /// An input that supplies `body` through the binding.
    fn supplying(&self, body: &Value) -> String {
        let member = if self.mapped { "payload" } else { "body" };
        json!({member: body}).to_string()
    }
    /// The direct preflight with `context`, a refusal's reason checked as a call's is.
    fn checked(&self, context: Option<&Value>) -> Flight {
        let request = self.request(context);
        flight(sdk::checked_preflight(&OpenApi::default(), &request))
    }
    /// The direct preflight without context, under `control`.
    fn direct(&self, control: &CancellationToken) -> Flight {
        let request = self.request(None);
        flight(OpenApi::default().preflight_details(&request, control))
    }
    /// A prepared source's preflight of the binding, without context, under `control`.
    fn prepared(&self, control: &CancellationToken) -> Flight {
        let data = sdk::source_data(&self.api, None);
        let document = sdk::document(self.kind, Some(&data), Some(&self.binding.to_string()));
        let source = document.source(sdk::SOURCE).unwrap();
        let live = CancellationToken::new();
        let source = OpenApi::default().prepare_source(source, &live);
        flight(source.preflight_details(sdk::BINDING, control))
    }
    /// The portable preflight with `context`, under `control`, which sends nothing.
    async fn portable(&self, context: Option<&Value>, control: CancellationToken) -> Flight {
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        let request = self.request(context);
        let pending = provider.preflight(request, control).unwrap();
        let outcome = pending.await;
        assert!(seen.borrow().is_empty(), "a preflight sends nothing");
        match outcome {
            Ok(None) => Flight::Ready,
            Ok(Some(_)) => Flight::Challenge,
            Err(error) => Flight::Ended(error.code().to_owned()),
        }
    }
}

/// What a refusal says: its code, class, remedy kind and target, and message.
type Said = (String, Option<RefusalClass>, String, String, Option<String>);

fn said(refusal: &Refusal) -> Said {
    (
        refusal.code().to_owned(),
        refusal.class(),
        refusal.remedy().kind().to_owned(),
        refusal.remedy().target().to_owned(),
        refusal.message().map(str::to_owned),
    )
}

/// A preflight's answer, with all a refusal says.
#[derive(Debug, PartialEq)]
enum Flight {
    Ready,
    Challenge,
    Refused(Said),
    Ended(String),
}

fn flight(result: Result<Preflight, InvocationError>) -> Flight {
    match result {
        Ok(Preflight::Ready) => Flight::Ready,
        Ok(Preflight::Challenge(_)) => Flight::Challenge,
        Ok(Preflight::Refused(why)) => Flight::Refused(said(&why)),
        Ok(other) => panic!("an unknown prediction: {other:?}"),
        Err(error) => Flight::Ended(error.code().to_owned()),
    }
}

/// A token cancelled before the preflight starts.
fn cancelled() -> CancellationToken {
    let token = CancellationToken::new();
    token.cancel();
    token
}

/// A call of `request` with `input`, or with no input value, through the recording host:
/// the requests it sent, or the reason it was refused with, which comes with `ERR_REFUSED`
/// and sends nothing.
async fn called(request: BindingRequest, input: Option<&str>) -> Result<Vec<Wire>, Said> {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let inputs: Vec<&str> = input.into_iter().collect();
    let (result, why) = sdk::diagnosed(&provider, request, &inputs).await;
    let sent = seen.borrow().clone();
    let error = match result {
        Ok(_) => return Ok(sent),
        Err(error) => error,
    };
    assert_eq!(error.code(), REFUSED, "{why:?}");
    assert!(sent.is_empty(), "a refused call sends nothing: {sent:?}");
    let why = why.expect("a refusal reports its reason");
    let refusal = sdk::openapi(&why).refusal().expect("an adapter refusal");
    Err(said(refusal))
}

/// The reason a call is refused with, before any request.
async fn refused(case: &str, request: BindingRequest, input: Option<&str>) -> Said {
    match called(request, input).await {
        Err(why) => why,
        Ok(sent) => panic!("{case}: sent {sent:?}"),
    }
}

/// The requests a call that is not refused sends.
async fn sent(case: &str, request: BindingRequest, input: &str) -> Vec<Wire> {
    match called(request, Some(input)).await {
        Ok(sent) => sent,
        Err(why) => panic!("{case}: refused {why:?}"),
    }
}

/// Check that the direct, prepared and portable preflights predict `expected` without
/// context, and that the direct one is Ready with the `answered` context.
async fn keeps(case: &str, target: &Target, expected: &Flight, answered: Option<&Value>) {
    let live = CancellationToken::new();
    assert_eq!(&target.checked(None), expected, "{case} direct");
    assert_eq!(&target.prepared(&live), expected, "{case} prepared");
    let portable = target.portable(None, live).await;
    assert_eq!(&portable, expected, "{case} portable");
    assert_eq!(target.checked(answered), Flight::Ready, "{case} answered");
}

/// The direct, prepared and portable preflights of `target`, each under a cancelled token.
async fn cancelled_flights(target: &Target) -> [Flight; 3] {
    let direct = target.direct(&cancelled());
    let prepared = target.prepared(&cancelled());
    let portable = target.portable(None, cancelled()).await;
    [direct, prepared, portable]
}

/// Check that a call supplying `body` is refused `request-media-unchosen`, `CannotBeSent`,
/// `bindingData /media`, and that the direct preflight, without context and with the context
/// that answers `ask`, and the prepared one predict that refusal, down to its message; the
/// portable one is `ERR_REFUSED`. The election refuses before the body is read.
async fn predicts_the_call(case: &str, target: &Target, ask: Ask, body: &Value) {
    let input = target.supplying(body);
    let why = refused(case, target.request(None), Some(input.as_str())).await;
    assert_eq!(why.0, UNCHOSEN, "{case}");
    assert_eq!(why.1, Some(RefusalClass::CannotBeSent), "{case}");
    let remedy = (why.2.as_str(), why.3.as_str());
    assert_eq!(remedy, ("bindingData", "/media"), "{case}");
    let predicted = Flight::Refused(why);
    for context in [None, answer(ask)] {
        let flight = target.checked(context.as_ref());
        assert_eq!(flight, predicted, "{case} {context:?}");
    }
    let live = CancellationToken::new();
    assert_eq!(target.prepared(&live), predicted, "{case} prepared");
    let found = target.portable(None, live).await;
    assert_eq!(found, Flight::Ended(REFUSED.into()), "{case} portable");
}

/// A required body under each open declaration, in each edition, method and member map,
/// with what a call asks for when nothing refuses first.
fn open_targets() -> Vec<(String, Target, Ask)> {
    let mut targets = Vec::new();
    for (kind, version) in EDITIONS {
        for &keys in open_choices(version) {
            for (method, mapped) in SHAPES {
                for &ask in asks(version) {
                    let case = format!("{version} {method} {keys:?} mapped={mapped} {ask:?}");
                    let api = description(version, method, keys, true, ask);
                    targets.push((case, bind(kind, api, method, mapped, None), ask));
                }
            }
        }
    }
    targets
}

/// Every call is refused before any request, and every preflight predicts the supplied
/// body's refusal ([`predicts_the_call`]). One body stands for any.
#[tokio::test]
async fn a_required_open_format_is_refused_in_preflight_as_every_call_is() {
    for (case, target, ask) in open_targets() {
        for input in [None, Some("{}")] {
            refused(&case, target.request(None), input).await;
        }
        predicts_the_call(&case, &target, ask, &json!({"a": 1})).await;
    }
}

/// A legitimate format beside a malformed key, or beside one the client cannot read or send,
/// leaves the call's election undecided, and `content` classes that `CannotBeSent`. The
/// preflight predicts that refusal in 3.0, 3.1 and 3.2, equal to the call's. It is the call's first obstruction; it does not say the other key
/// could be sent if named.
#[tokio::test]
async fn mixed_keys_the_call_refuses_as_a_choice_are_refused_in_preflight() {
    for &(kind, version) in &EDITIONS[1..] {
        for &keys in MIXED {
            for mapped in [false, true] {
                for &ask in asks(version) {
                    let case = format!("{version} {keys:?} mapped={mapped} {ask:?}");
                    let api = description(version, "post", keys, true, ask);
                    let target = bind(kind, api, "post", mapped, None);
                    predicts_the_call(&case, &target, ask, &json!({"a": 1})).await;
                }
            }
        }
    }
}

/// Two forms whose schema admits no object leave the call's election
/// undecided too, so the preflight predicts the supplied body's `request-media-unchosen`, as
/// the call gives it, for a body the schema admits. That is only the first obstruction: a
/// `media` naming either form elects it, and the same body is then refused
/// `body-unsendable`. A pull, which judges the declaration, reports `form-body-non-object`
/// against the description instead; that is current behaviour, unchanged and not pinned here.
#[tokio::test]
async fn forms_admitting_no_object_are_refused_in_preflight_as_the_call_first_is() {
    let body = json!("text");
    for &(kind, version) in &EDITIONS[1..] {
        for mapped in [false, true] {
            for &ask in asks(version) {
                let case = format!("{version} forms mapped={mapped} {ask:?}");
                let api = non_object_forms(version, ask);
                let target = bind(kind, api, "post", mapped, None);
                predicts_the_call(&case, &target, ask, &body).await;
                let input = target.supplying(&body);
                for &media in FORMS {
                    let api = non_object_forms(version, ask);
                    let named = bind(kind, api, "post", mapped, Some(media));
                    let request = named.request(answer(ask).as_ref());
                    let why = refused(&case, request, Some(input.as_str())).await;
                    assert_eq!(why.0, UNSENDABLE, "{case} {media}");
                    assert_eq!(why.1, Some(RefusalClass::CannotBeSent), "{case} {media}");
                }
            }
        }
    }
}

/// A `media` naming one of the open formats, and an optional body under the same
/// declaration, keep their prediction in each edition: Ready or the credential challenge,
/// and Ready once answered. The answered call is sent, to the declared origin with the
/// credential: under the named media with the body, or with no body when the optional one is
/// left out. An optional body supplied without `media` is refused, as before.
#[tokio::test]
async fn named_media_and_optional_bodies_keep_their_prediction_and_are_sent() {
    let body = json!({"a": 1});
    for (kind, version) in EDITIONS {
        for (method, mapped) in SHAPES {
            for ask in [Ask::Nothing, Ask::Credential] {
                let case = format!("{version} {method} mapped={mapped} {ask:?}");
                let (answered, expected) = (answer(ask), prediction(ask));
                let api = description(version, method, JSON_ALTERNATIVES, true, ask);
                let named = bind(kind, api, method, mapped, Some(MERGE));
                let api = description(version, method, JSON_ALTERNATIVES, false, ask);
                let optional = bind(kind, api, method, mapped, None);
                for target in [&named, &optional] {
                    keeps(&case, target, &expected, answered.as_ref()).await;
                }
                let input = named.supplying(&body);
                let request = named.request(answered.as_ref());
                let wires = sent(&case, request, &input).await;
                let [wire] = wires.as_slice() else {
                    panic!("{case}: {wires:?}");
                };
                assert_eq!(wire.method, method.to_ascii_uppercase(), "{case}");
                assert_eq!(wire.target, format!("{ORIGIN}/items"), "{case}");
                assert_eq!(wire.header("content-type"), Some(MERGE), "{case}");
                assert_eq!(wire.body.as_deref(), Some(r#"{"a":1}"#), "{case}");
                let key = matches!(ask, Ask::Credential).then_some("abc");
                assert_eq!(wire.header("x-key"), key, "{case}");
                let request = optional.request(answered.as_ref());
                let wires = sent(&case, request, "{}").await;
                let [wire] = wires.as_slice() else {
                    panic!("{case}: {wires:?}");
                };
                assert_eq!(wire.header("content-type"), None, "{case}");
                assert_eq!(wire.body, None, "{case}");
                let request = optional.request(answered.as_ref());
                let why = refused(&case, request, Some(input.as_str())).await;
                assert_eq!(why.0, UNCHOSEN, "{case}");
            }
        }
    }
}

/// Declarations whose supplied-body refusal is not `CannotBeSent` keep their prediction in
/// 3.0, 3.1 and 3.2: repeated keys, which are unusable, and a sole key the client cannot
/// read. A supplied body is refused as before, with the class it gets, and nothing is sent.
/// These pin the existing prediction; they do not endorse it.
#[tokio::test]
async fn unusable_and_unreadable_declarations_keep_their_prediction() {
    let declared = [
        (REPEATED, RefusalClass::Unusable),
        (STAR, RefusalClass::NotSupported),
    ];
    for &(kind, version) in &EDITIONS[1..] {
        for (keys, class) in declared {
            for mapped in [false, true] {
                for ask in [Ask::Nothing, Ask::Credential] {
                    let case = format!("{version} {keys:?} mapped={mapped} {ask:?}");
                    let api = description(version, "post", keys, true, ask);
                    let target = bind(kind, api, "post", mapped, None);
                    let input = target.supplying(&json!({"a": 1}));
                    let request = target.request(None);
                    let why = refused(&case, request, Some(input.as_str())).await;
                    assert_eq!(why.0, UNCHOSEN, "{case}");
                    assert_eq!(why.1, Some(class), "{case}");
                    let (answered, expected) = (answer(ask), prediction(ask));
                    keeps(&case, &target, &expected, answered.as_ref()).await;
                }
            }
        }
    }
}

/// A refusal predicted before the body's format keeps its reason. The context's credentials
/// key is no canonical origin. A call refuses the body first and never reads that context;
/// the preflight, which reads it, refuses `credentials-origin-invalid` as it does for an
/// elected body, and the portable answer is `ERR_REFUSED`.
#[tokio::test]
async fn an_earlier_refusal_keeps_its_reason() {
    let invalid = json!({"credentials": {format!("{ORIGIN}/"): {"Key": "abc"}}});
    for (kind, version) in EDITIONS {
        for mapped in [false, true] {
            let case = format!("{version} mapped={mapped}");
            let api = description(version, "post", JSON_ALTERNATIVES, true, Ask::Credential);
            let open = bind(kind, api, "post", mapped, None);
            let api = description(version, "post", ELECTED, true, Ask::Credential);
            let elected = bind(kind, api, "post", mapped, None);
            let input = open.supplying(&json!({"a": 1}));
            let request = open.request(Some(&invalid));
            let why = refused(&case, request, Some(input.as_str())).await;
            assert_eq!(why.0, UNCHOSEN, "{case}");
            let flight = open.checked(Some(&invalid));
            assert_eq!(flight, elected.checked(Some(&invalid)), "{case} elected");
            let Flight::Refused(why) = &flight else {
                panic!("{case}: {flight:?}");
            };
            assert_eq!(why.0, ORIGIN_INVALID, "{case}");
            let control = CancellationToken::new();
            let found = open.portable(Some(&invalid), control).await;
            assert_eq!(found, Flight::Ended(REFUSED.into()), "{case} portable");
        }
    }
}

/// A constant whole query the client cannot write, beside a required body whose media type is
/// not elected. A call elects the body's media type before the client reads the query, so both
/// name the media type, whether the author has yet to choose one or the declaration is
/// unusable. With a body that is elected, or an optional one, both name the query.
#[tokio::test]
async fn an_unwritable_constant_query_is_reported_after_the_media_of_a_required_body() {
    let (kind, version) = EDITIONS[3];
    for (keys, required, code) in [
        (JSON_ALTERNATIVES, true, UNCHOSEN),
        (REPEATED, true, UNCHOSEN),
        (ELECTED, true, UNSENDABLE),
        (JSON_ALTERNATIVES, false, UNSENDABLE),
    ] {
        for ask in [Ask::Nothing, Ask::Credential] {
            let case = format!("{keys:?} required={required} {ask:?}");
            let mut api = description(version, "post", keys, required, ask);
            api["paths"]["/items"]["post"]["parameters"] = json!([{
                "name": "filter", "in": "querystring",
                "content": {"application/x-www-form-urlencoded": {
                    "schema": {"type": "object", "properties": {"v": {"type": "object"}}},
                    "encoding": {"v": {"style": "deepObject", "explode": true}}
                }}
            }]);
            let mut target = bind(kind, api, "post", true, None);
            target.binding["input"]["querystring"] =
                json!({"filter": {"const": {"v": {"a[b": "x"}}}});
            let input = if required {
                target.supplying(&json!({"a": 1}))
            } else {
                "{}".to_owned()
            };
            for context in [None, answer(ask)] {
                let request = target.request(context.as_ref());
                let why = refused(&case, request, Some(input.as_str())).await;
                assert_eq!(why.0, code, "{case}");
                let flight = target.checked(context.as_ref());
                assert_eq!(flight, Flight::Refused(why), "{case}");
            }
        }
    }
}

/// A preflight whose token is cancelled before it starts answers what it answers for an
/// elected body, on the direct, prepared and portable paths, in each edition and for each
/// ask: where a path reaches no cancellation checkpoint, that is still Ready or the
/// challenge. Pinned as unchanged, not endorsed.
#[tokio::test]
async fn a_cancelled_preflight_keeps_its_answer() {
    for (kind, version) in EDITIONS {
        for &ask in asks(version) {
            for mapped in [false, true] {
                let case = format!("{version} mapped={mapped} {ask:?}");
                let api = description(version, "post", JSON_ALTERNATIVES, true, ask);
                let open = bind(kind, api, "post", mapped, None);
                let api = description(version, "post", ELECTED, true, ask);
                let elected = bind(kind, api, "post", mapped, None);
                let flights = cancelled_flights(&open).await;
                assert_eq!(flights, cancelled_flights(&elected).await, "{case}");
            }
        }
    }
}

/// A required body cannot be omitted to get around a charset exclusion. An
/// author may still have a declared alternative that takes the same text.
#[tokio::test]
async fn an_excluded_body_charset_cannot_be_repaired_by_changing_the_text() {
    const ISO: &str = "text/plain; charset=iso-8859-1";
    const UTF: &str = "text/plain; charset=utf-8";
    const ASCII: &str = "text/plain; charset=us-ascii";
    for (kind, version) in EDITIONS {
        let body = |keys: &[&str], mapped, media| {
            let api = description(version, "post", keys, true, Ask::Nothing);
            bind(kind, api, "post", mapped, media)
        };
        let fixed = body(&[ISO], false, None);
        let mapped = body(&[ISO], true, None);
        let mut literal = body(&[ISO], false, None);
        literal.binding["input"] = json!({"body":{"const":"abc"}});
        let different = body(
            &[ISO, "text/plain; version=3; charset=utf-8"],
            false,
            Some(ISO),
        );
        for (target, input) in [
            (&fixed, r#"{"body":"abc"}"#),
            (&fixed, r#"{"body":""}"#),
            (&fixed, r#"{"body":"résumé"}"#),
            (&mapped, r#"{"payload":"abc"}"#),
            (&literal, "{}"),
            (&different, r#"{"body":"abc"}"#),
        ] {
            let why = refused(version, target.request(None), Some(input)).await;
            assert_eq!(why.0, UNSENDABLE, "{version}");
            assert_eq!(why.1, Some(RefusalClass::Excluded), "{version}");
            assert_eq!(
                (why.2.as_str(), why.3.as_str()),
                ("ruledLimit", "OA31-074"),
                "{version}"
            );
        }
        for keys in [&[ISO, UTF][..], &["text/*"][..]] {
            let input = r#"{"body":"abc"}"#;
            let choice = body(keys, false, Some(ISO));
            let why = refused(version, choice.request(None), Some(input)).await;
            assert_eq!(why.0, UNSENDABLE, "{version}");
            assert_eq!(why.1, Some(RefusalClass::Excluded), "{version}");
            assert_eq!(
                (why.2.as_str(), why.3.as_str()),
                ("bindingData", "/media"),
                "{version}"
            );
            assert!(why.4.unwrap().contains(UTF), "{version}");
            let alternate = body(keys, false, Some(UTF));
            let wires = sent(version, alternate.request(None), input).await;
            assert_eq!(wires.len(), 1, "{version}");
            assert_eq!(wires[0].header("content-type"), Some(UTF), "{version}");
            assert_eq!(wires[0].body.as_deref(), Some("abc"), "{version}");
        }
        if kind != KIND_20 {
            let mut changed = body(&[ISO, UTF], false, Some(ISO));
            let content = &mut changed.api["paths"]["/items"]["post"]["requestBody"]["content"];
            content[ISO]["schema"] = json!({"type":"string"});
            content[UTF]["schema"] = json!({"type":"string","pattern":"^z"});
            let why = refused(version, changed.request(None), Some(r#"{"body":"abc"}"#)).await;
            assert_eq!(why.1, Some(RefusalClass::Excluded), "{version}");
            assert_eq!(
                (why.2.as_str(), why.3.as_str()),
                ("ruledLimit", "OA31-074"),
                "{version}"
            );
            assert!(!why.4.unwrap().contains("to select UTF-8"), "{version}");
            let content = &mut changed.api["paths"]["/items"]["post"]["requestBody"]["content"];
            content[UTF]["schema"] = json!({"type":"string"});
            let why = refused(version, changed.request(None), Some(r#"{"body":"abc"}"#)).await;
            assert_eq!(
                (why.2.as_str(), why.3.as_str()),
                ("bindingData", "/media"),
                "{version}"
            );
        }
        let ascii = body(&[ASCII], false, None);
        let why = refused(version, ascii.request(None), Some(r#"{"body":"résumé"}"#)).await;
        assert_eq!(why.1, Some(RefusalClass::CannotBeSent), "{version}");
        assert_eq!(
            (why.2.as_str(), why.3.as_str()),
            ("input", "/body"),
            "{version}"
        );
        let wires = sent(version, ascii.request(None), r#"{"body":"abc"}"#).await;
        assert_eq!(wires.len(), 1, "{version}");
        assert_eq!(wires[0].body.as_deref(), Some("abc"), "{version}");
    }
}

/// Even a dynamic reference with a static target currently stops the form
/// reader before it examines any supplied member. No value repairs that.
#[tokio::test]
async fn an_unsupported_form_schema_is_not_an_input_error() {
    const FORM: &str = "multipart/form-data";
    const INPUT: &str = r#"{"body":{"code":"hello"}}"#;
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let form = |reference: &str, mapped| {
            let mut api = description(version, "post", &[FORM], true, Ask::Nothing);
            api["components"]["schemas"] = json!({"Code":{"type":"string"}});
            api["paths"]["/items"]["post"]["requestBody"]["content"][FORM] = json!({
                "schema":{"type":"object","required":["code"],
                    "properties":{"code":{reference:"#/components/schemas/Code"}}}
            });
            bind(kind, api, "post", mapped, None)
        };
        let direct = form("$dynamicRef", false);
        let mapped = form("$dynamicRef", true);
        let mut literal = form("$dynamicRef", false);
        literal.binding["input"] = json!({"body":{"const":{"code":"hello"}}});
        for (target, input) in [
            (&direct, INPUT),
            (&mapped, r#"{"payload":{"code":"abcd"}}"#),
            (&literal, "{}"),
        ] {
            let why = refused(version, target.request(None), Some(input)).await;
            assert_eq!(why.0, UNSENDABLE, "{version}");
            assert_eq!(why.1, Some(RefusalClass::NotSupported), "{version}");
            assert_eq!(
                (why.2.as_str(), why.3.as_str()),
                ("implementation", "the declared form schema"),
                "{version}"
            );
            let message = why.4.unwrap();
            assert!(
                message.contains("Use an implementation that supports the declared form schema.")
            );
            assert!(!message.contains("Correct the invocation input"));
            assert!(!message.contains("Correct binding data"));
        }

        let ordinary = form("$ref", false);
        let wires = sent(version, ordinary.request(None), INPUT).await;
        assert_eq!(wires.len(), 1, "{version}");
        let body = wires[0].body.as_deref().unwrap();
        assert!(body.contains("name=\"code\""));
        assert!(body.contains("Content-Type: text/plain\r\n\r\nhello\r\n"));
        let why = refused(version, ordinary.request(None), Some(r#"{"body":42}"#)).await;
        assert_eq!((why.2.as_str(), why.3.as_str()), ("input", "/body"));

        let mut optional = form("$dynamicRef", false);
        optional.api["paths"]["/items"]["post"]["requestBody"]["required"] = json!(false);
        let wires = sent(version, optional.request(None), "{}").await;
        assert_eq!(wires.len(), 1, "{version}");
        assert_eq!(wires[0].body, None, "{version}");
    }
}

/// A Swagger Content-Type parameter can rule out an otherwise selectable text key.
/// Follow the suggestion when it is usable and count the actual request.
#[tokio::test]
async fn a_charset_repair_respects_the_effective_content_type() {
    const ISO: &str = "text/plain; charset=iso-8859-1";
    const UTF: &str = "text/plain; charset=utf-8";
    const JSON: &str = "application/json";
    const BODY: &str = r#"{"body":"abc"}"#;
    let target = |media, header: Value| {
        let mut api = description("2.0", "post", &[ISO, UTF, JSON], true, Ask::Nothing);
        let parameters = &mut api["paths"]["/items"]["post"]["parameters"];
        parameters[0]["schema"] = json!({"type":"string"});
        parameters.as_array_mut().unwrap().push(header);
        bind(KIND_20, api, "post", false, Some(media))
    };
    let restricted =
        json!({"name":"Content-Type","in":"header","type":"string","enum":[ISO, JSON]});
    let open = json!({"name":"content-TYPE","in":"header","type":"string","enum":[ISO, UTF]});
    let input = json!({"body":"abc","header":{"content-TYPE":ISO}}).to_string();
    for (header, constant, value) in [
        (restricted.clone(), false, BODY),
        (open.clone(), false, input.as_str()),
        (open.clone(), true, "{}"),
    ] {
        let request = |media| {
            let mut choice = target(media, header.clone());
            if constant {
                choice.binding["input"] =
                    json!({"body":{"const":"abc"},"header":{"content-TYPE":{"const":ISO}}});
            }
            choice.request(None)
        };
        let why = refused("blocked", request(ISO), Some(value)).await;
        assert_eq!(why.0, UNSENDABLE);
        assert_eq!(why.1, Some(RefusalClass::Excluded));
        assert_eq!((why.2.as_str(), why.3.as_str()), ("ruledLimit", "OA31-074"));
        assert!(!why.4.unwrap().contains("to select UTF-8"));
        refused("header conflict", request(UTF), Some(value)).await;
    }
    // The writer does not decide these constraints. It cannot assert that
    // changing only the media respects them, even for a permissive pattern.
    for constraint in [
        json!({"pattern":"^application/json$"}),
        json!({"pattern":".*"}),
        json!({"format":"date"}),
    ] {
        let mut header = open.clone();
        header
            .as_object_mut()
            .unwrap()
            .extend(constraint.as_object().unwrap().clone());
        let why = refused("unproven", target(ISO, header).request(None), Some(BODY)).await;
        assert_eq!((why.2.as_str(), why.3.as_str()), ("ruledLimit", "OA31-074"));
        assert!(!why.4.unwrap().contains("to select UTF-8"));
    }
    let why = refused(
        "usable",
        target(ISO, open.clone()).request(None),
        Some(BODY),
    )
    .await;
    assert_eq!((why.2.as_str(), why.3.as_str()), ("bindingData", "/media"));
    assert!(why.4.unwrap().contains(UTF));
    for (media, header) in [(UTF, open), (JSON, restricted)] {
        let wires = sent("allowed", target(media, header).request(None), BODY).await;
        assert_eq!(wires.len(), 1);
        assert_eq!(wires[0].header("content-type"), Some(media));
    }
}

/// The body produces the actual Content-Type. A header pattern constrains
/// that spelling, even when the parameter is optional and omitted.
#[tokio::test]
async fn a_generated_content_type_must_respect_its_pattern() {
    const UTF: &str = "text/plain; charset=utf-8";
    const ASCII: &str = r#"{"body":"abc"}"#;
    const OTHER: &str = r#"{"body":"résumé"}"#;
    const RESTRICT: &str = "^(text/plain; charset=iso-8859-1|application/json)$";
    let target = |key, pattern: &str, ask| {
        let mut api = description("2.0", "post", &[key], true, ask);
        let parameters = &mut api["paths"]["/items"]["post"]["parameters"];
        parameters[0]["schema"] = json!({"type":"string"});
        parameters.as_array_mut().unwrap().push(json!({
            "name":"Content-Type","in":"header","type":"string","pattern":pattern
        }));
        bind(KIND_20, api, "post", false, None)
    };
    for (key, pattern, input) in [
        (UTF, RESTRICT, ASCII),
        (UTF, "^TEXT", ASCII),
        ("text/plain", "^text/plain$", OTHER),
    ] {
        let t = target(key, pattern, Ask::Nothing);
        let why = refused(pattern, t.request(None), Some(input)).await;
        assert_eq!(why.0, UNSENDABLE);
        assert_eq!(why.1, Some(RefusalClass::CannotBeSent));
        let note = why.4.as_deref().expect("pattern conflict message");
        assert!(note.contains("For this body and media choice"));
        for misleading in [
            "Change either",
            "cannot both",
            "Correct the description",
            "Leave the body out",
        ] {
            assert!(!note.contains(misleading), "{note}");
        }
        assert!(why.3.ends_with("/pattern"));
    }
    let blocked = target(UTF, RESTRICT, Ask::Credential);
    let why = refused("pre-context", blocked.request(None), Some(ASCII)).await;
    assert_eq!(why.0, UNSENDABLE);
    assert_eq!(blocked.checked(None), Flight::Refused(why.clone()));
    assert_eq!(
        blocked.prepared(&CancellationToken::new()),
        Flight::Refused(why)
    );
    let unsupported = target(UTF, "(?=text)", Ask::Nothing);
    let why = refused("unimplemented", unsupported.request(None), Some(ASCII)).await;
    assert_eq!(why.1, Some(RefusalClass::NotSupported));
    for (key, pattern, input, actual) in [
        ("application/json", RESTRICT, ASCII, "application/json"),
        (UTF, "plain", ASCII, UTF),
        ("text/plain", "^text/plain$", ASCII, "text/plain"),
        ("text/plain", "charset=utf-8$", OTHER, UTF),
    ] {
        let t = target(key, pattern, Ask::Nothing);
        let wires = sent(pattern, t.request(None), input).await;
        assert_eq!(wires.len(), 1);
        assert_eq!(wires[0].header("content-type"), Some(actual));
    }
}

/// A missing API key cannot change a multipart boundary or make an
/// unsupported pattern evaluable. The probe must never contact the host.
#[tokio::test]
async fn a_generated_multipart_field_is_checked_before_a_credential_challenge() {
    const INPUT: &str = r#"{"formData":{"note":"abc"}}"#;
    let target = |pattern: &str| {
        let mut api = description(
            "2.0",
            "post",
            &["multipart/form-data"],
            true,
            Ask::Credential,
        );
        api["paths"]["/items"]["post"]["parameters"] = json!([
            {"name":"note","in":"formData","required":true,"type":"string"},
            {"name":"Content-Type","in":"header","type":"string","pattern":pattern}
        ]);
        bind(KIND_20, api, "post", false, None)
    };
    let context = answer(Ask::Credential).unwrap();
    for (pattern, class) in [
        ("[x]", RefusalClass::NotSupported),
        ("^multipart/form-data$", RefusalClass::CannotBeSent),
    ] {
        let t = target(pattern);
        let why = refused(pattern, t.request(None), Some(INPUT)).await;
        assert_eq!(why.0, UNSENDABLE);
        assert_eq!(why.1, Some(class));
        assert_eq!(
            refused(pattern, t.request(Some(&context)), Some(INPUT)).await,
            why
        );
    }
    let t = target("^multipart/form-data; boundary=.+$");
    assert_eq!(t.checked(None), Flight::Challenge);
    let requests = sent("matching", t.request(Some(&context)), INPUT).await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
}

/// The input can affect the charset, but it cannot make an unavailable
/// pattern implementation available. Optional bodies can still be omitted.
#[tokio::test]
async fn a_required_text_body_with_an_unsupported_header_pattern_never_needs_a_key() {
    let target = |required, pattern: &str| {
        let mut api = description("2.0", "post", &["text/plain"], required, Ask::Credential);
        api["paths"]["/items"]["post"]["parameters"] = json!([
            {"name":"value","in":"body","required":required,"schema":{"type":"string"}},
            {"name":"Content-Type","in":"header","type":"string","pattern":pattern}
        ]);
        bind(KIND_20, api, "post", false, None)
    };
    let required = target(true, "^[t]ext/");
    let why = refused("ascii", required.request(None), Some(r#"{"body":"abc"}"#)).await;
    assert_eq!(why.0, UNSENDABLE);
    assert_eq!(why.1, Some(RefusalClass::NotSupported));
    let labelled = refused("utf8", required.request(None), Some(r#"{"body":"été"}"#)).await;
    assert_eq!(labelled, why);
    let expected = Flight::Refused(why);
    assert_eq!(required.checked(None), expected);
    assert_eq!(required.checked(answer(Ask::Credential).as_ref()), expected);
    assert_eq!(required.prepared(&CancellationToken::new()), expected);
    assert_eq!(
        required.portable(None, CancellationToken::new()).await,
        Flight::Ended(REFUSED.into())
    );
    assert_eq!(target(false, "^[t]ext/").checked(None), Flight::Challenge);
    assert_eq!(
        target(true, "^text/plain$").checked(None),
        Flight::Challenge
    );
}
