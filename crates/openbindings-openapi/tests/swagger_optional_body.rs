//! The media type a Swagger 2.0 body goes under, from the effective `consumes` and the body
//! parameter's schema (OA20-027, OA20-048): a sole type, JSON beside other types or with none
//! listed, and the binding's `media` where the schema leaves a choice open. The types of forms
//! never carry a body (OA20-030). An optional body no type can carry leaves the operation
//! usable without it, with no body and no `Content-Type`, and only a supplied one is refused.
//! Each case covers a fresh pull, a stored binding, a preflight or a call over a recording
//! host.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::ConformantDocument;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, OpenApi, Preflight};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, host};

const JSON: &str = "application/json";
const VENDOR: &str = "application/vnd.example+json";
const TEXT_JSON: &str = "text/json";
const TEXT: &str = "text/plain";
const TAR: &str = "application/x-tar";
const FORM: &str = "application/x-www-form-urlencoded";
const MULTIPART: &str = "multipart/form-data";
const UNSENDABLE: &str = "body-unsendable";
const UNCHOSEN: &str = "request-media-unchosen";
const BODY: &str = r#"{"n":1.50}"#;

/// One operation, `method` at `/items`, with a body parameter and `consumes` when given.
fn api(method: &str, consumes: Option<&[&str]>, required: bool) -> Value {
    let mut api = json!({
        "swagger": "2.0",
        "info": {"title": "Optional bodies", "version": "1"},
        "host": "legacy.example",
        "schemes": ["https"],
        "paths": {"/items": {method: {
            "operationId": "item",
            "parameters": [
                {"name": "q", "in": "query", "type": "string"},
                {"name": "body", "in": "body", "required": required, "schema": {"type": "object"}}
            ],
            "responses": {"204": {"description": "done"}}
        }}}
    });
    if let Some(consumes) = consumes {
        api["paths"]["/items"][method]["consumes"] = json!(consumes);
    }
    api
}

/// Binding data placing `payload` as the body.
fn data(method: &str, media: Option<&str>) -> Value {
    let mut data = json!({"path": "/items", "method": method, "input": {"body": "payload"}});
    if let Some(media) = media {
        data["media"] = json!(media);
    }
    data
}

fn supplied() -> String {
    format!(r#"{{"payload":{BODY}}}"#)
}

fn stored(api: &Value, data: &Value) -> ConformantDocument {
    sdk::document(
        KIND_20,
        Some(&sdk::source_data(api, None)),
        Some(&data.to_string()),
    )
}

#[derive(Debug)]
struct Call {
    completed: bool,
    refusal: Option<String>,
    sent: Vec<Wire>,
}
impl Call {
    /// One request reached the host, with exactly this content type and body.
    fn sent(&self, case: &str, media: Option<&str>, body: Option<&str>) {
        assert!(self.completed && self.sent.len() == 1, "{case}: {self:?}");
        assert_eq!(self.sent[0].header("content-type"), media, "{case}");
        assert_eq!(self.sent[0].body.as_deref(), body, "{case}");
    }
    /// Nothing reached the host.
    fn refused(&self, case: &str, code: &str) {
        assert!(!self.completed && self.sent.is_empty(), "{case}: {self:?}");
        assert_eq!(self.refusal.as_deref(), Some(code), "{case}: {self:?}");
    }
}

async fn call_request(request: BindingRequest, input: &str) -> Call {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = why.as_ref().and_then(|why| sdk::openapi(why).refusal());
    let sent = seen.borrow().clone();
    Call {
        completed: result.is_ok(),
        refusal: refusal.map(|refusal| refusal.code().to_owned()),
        sent,
    }
}

async fn call(api: &Value, data: &Value, input: &str) -> Call {
    call_request(BindingRequest::new(stored(api, data), sdk::BINDING), input).await
}

fn preflight(request: &BindingRequest) -> Preflight {
    sdk::checked_preflight(&OpenApi::default(), request).unwrap()
}

async fn pull(source: &str) -> sdk::Pulled {
    sdk::pull_new(&OpenApi::default(), KIND_20, source)
        .await
        .unwrap_or_else(|_| panic!("the pull completes"))
}

/// The report's row for `binding` after pulling `document`'s source again, with the
/// document the pull leaves.
async fn repull(document: ConformantDocument, binding: &str) -> (Value, ConformantDocument) {
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .unwrap_or_else(|_| panic!("the pull completes"));
    let result = sdk::result_json(&pulled.result);
    let rows = result["report"]["existing"].as_array().unwrap();
    let row = rows.iter().find(|row| row["binding"] == binding);
    (row.expect("a row for the binding").clone(), pulled.document)
}

/// A fresh pull offers the operation without its body and says why in words holding `why`.
/// The binding works, and an unchanged source leaves it current.
async fn offered_without_its_body(api: &Value, method: &str, why: &str, case: &str) {
    let pulled = pull(&sdk::source_data(api, None)).await;
    let result = sdk::result_json(&pulled.result);
    let key = sdk::binding_for(&pulled.result, "/items", method)
        .unwrap_or_else(|| panic!("{case}: {result}"));
    let offered = &result["additions"]["bindings"][key.as_str()]["data"];
    assert!(offered.get("media").is_none(), "{case}: {offered}");
    assert!(offered["input"].get("body").is_none(), "{case}: {offered}");
    let added = sdk::added(&pulled.result)[0].to_string();
    assert!(added.contains(why), "{case}: {added}");
    let request = BindingRequest::new(pulled.document.clone(), key.as_str());
    assert!(matches!(preflight(&request), Preflight::Ready), "{case}");
    call_request(request, "{}").await.sent(case, None, None);
    let (row, _) = repull(pulled.document, &key).await;
    assert_eq!(row["status"], "current", "{case}: {row}");
}

/// `api("post", ..)` with a required body of this `schema`, beside a `definitions` entry.
fn typed(consumes: Option<&[&str]>, schema: Value) -> Value {
    let mut api = api("post", consumes, true);
    api["paths"]["/items"]["post"]["parameters"][1]["schema"] = schema;
    api["definitions"] = json!({"Raw": {"type": "string", "format": "binary"}});
    api
}

/// What a body gives: its `Content-Type` and content, or the refusal's code.
type Outcome = Result<(&'static str, &'static str), &'static str>;

async fn check(api: &Value, media: Option<&str>, body: &str, expected: Outcome) {
    let case = format!("{} media={media:?} {body}", api["paths"]["/items"]["post"]);
    let made = call(
        api,
        &data("post", media),
        &format!(r#"{{"payload":{body}}}"#),
    )
    .await;
    match expected {
        Ok((media, content)) => made.sent(&case, Some(media), Some(content)),
        Err(code) => made.refused(&case, code),
    }
}

/// A sole concrete type is the type whatever the schema says, equal to its own row of the
/// content table; one JSON type among several is chosen in any order; and with a range or
/// nothing listed the body goes as `application/json`. Types of forms count for nothing.
#[tokio::test]
async fn the_declarations_choose_one_type() {
    let object = || json!({"type": "object"});
    let sent = |media| Ok((media, BODY));
    for (consumes, schema, body, expected) in [
        (Some(&[JSON, TEXT][..]), object(), BODY, sent(JSON)),
        (Some(&[TEXT, JSON]), object(), BODY, sent(JSON)),
        (Some(&[TAR, VENDOR]), object(), BODY, sent(VENDOR)),
        (Some(&[TEXT_JSON, JSON, TEXT]), object(), BODY, sent(JSON)),
        (Some(&[TEXT_JSON, TEXT]), object(), BODY, sent(TEXT_JSON)),
        (Some(&[FORM, JSON, MULTIPART]), object(), BODY, sent(JSON)),
        (Some(&[JSON, "*/*"]), object(), BODY, sent(JSON)),
        (Some(&["application/*"]), object(), BODY, sent(JSON)),
        (None, object(), BODY, sent(JSON)),
        (Some(&[]), object(), BODY, sent(JSON)),
        (None, json!({}), BODY, sent(JSON)),
        // A sole type beside a form's is still the only one open to the body.
        (Some(&[MULTIPART, VENDOR]), object(), BODY, sent(VENDOR)),
        // Text is the string itself, and any type but JSON and text the octets of its Base64.
        (
            Some(&[TEXT]),
            json!({"type": "string"}),
            r#""hi""#,
            Ok((TEXT, "hi")),
        ),
        (
            Some(&["text/xml"]),
            json!({}),
            r#""<a/>""#,
            Ok(("text/xml", "<a/>")),
        ),
        (
            Some(&[TAR]),
            json!({"$ref": "#/definitions/Raw"}),
            r#""aGk=""#,
            Ok((TAR, "hi")),
        ),
        (Some(&["application/xml"]), object(), BODY, Err(UNSENDABLE)),
        (Some(&[TAR]), json!({}), r#""not Base64""#, Err(UNSENDABLE)),
        // Nothing chooses between types none of which is JSON, or between two JSON types.
        (Some(&[TEXT, TAR]), object(), BODY, Err(UNCHOSEN)),
        (Some(&[JSON, VENDOR]), object(), BODY, Err(UNCHOSEN)),
        (Some(&["text/*"]), json!({}), r#""hi""#, Err(UNCHOSEN)),
    ] {
        check(&typed(consumes, schema), None, body, expected).await;
    }
}

/// A string or binary schema leaves the choice open where another type listed, or any type
/// when none is, would carry the value as it is. `media` then chooses either.
#[tokio::test]
async fn a_string_or_binary_schema_beside_text_or_octets_needs_media() {
    let string = || json!({"type": "string"});
    let raw = || json!({"$ref": "#/definitions/Raw"});
    let sent = Ok((JSON, r#""aGk=""#));
    let held = Err(UNCHOSEN);
    for (consumes, schema, expected) in [
        (None, string(), held),
        (None, json!({"type": ["null", "string"]}), held),
        (None, json!({"allOf": [raw()]}), held),
        (None, json!({"format": "binary"}), held),
        (None, json!({"$ref": "#/definitions/Gone"}), held),
        (Some(&[JSON, TEXT][..]), string(), held),
        (Some(&[JSON, "text/*"]), string(), held),
        (Some(&[JSON, TAR]), raw(), held),
        (Some(&["application/*"]), raw(), held),
        // Nothing listed carries the string itself, or another binary type.
        (Some(&[JSON, TAR]), string(), sent),
        (Some(&[JSON, TEXT_JSON]), raw(), sent),
        (Some(&["application/*"]), string(), sent),
        (Some(&[JSON, FORM]), raw(), sent),
        (Some(&[JSON]), raw(), sent),
        // The schema's own type rules a string out, whatever a reference beside it hides.
        (
            None,
            json!({"type": "array", "allOf": [{"$ref": "#/definitions/Gone"}]}),
            Ok((JSON, r#""aGk=""#)),
        ),
    ] {
        let api = typed(consumes, schema);
        check(&api, None, r#""aGk=""#, expected).await;
        check(&api, Some(JSON), r#""aGk=""#, sent).await;
    }
    check(
        &typed(None, string()),
        Some(TEXT),
        r#""aGk=""#,
        Ok((TEXT, "aGk=")),
    )
    .await;
    check(&typed(None, raw()), Some(TAR), r#""aGk=""#, Ok((TAR, "hi"))).await;
}

/// `media` names a listed type, or any type but a form's when none is listed.
#[tokio::test]
async fn media_names_a_listed_type() {
    let listed = typed(Some(&[JSON, TEXT, FORM]), json!({"type": "string"}));
    check(&listed, Some(TEXT), r#""hi""#, Ok((TEXT, "hi"))).await;
    check(&listed, Some(TAR), r#""aGk=""#, Err("media-unmatched")).await;
    let range = typed(Some(&["application/*"]), json!({"type": "object"}));
    check(&range, Some(VENDOR), BODY, Ok((VENDOR, BODY))).await;
    let open = typed(None, json!({"type": "object"}));
    check(&open, Some(VENDOR), BODY, Ok((VENDOR, BODY))).await;
    for api in [&listed, &range, &open] {
        check(api, Some(FORM), r#"{"a":"b"}"#, Err(UNSENDABLE)).await;
    }
    let wildcard = typed(Some(&["*/*"]), json!({"type": "object"}));
    check(&wildcard, Some(MULTIPART), r#"{"a":"b"}"#, Err(UNSENDABLE)).await;
}

/// A pull offers the body under the type the declarations choose, and leaves one they leave
/// open to the author, in the words of `consumes` (OA20-045).
#[tokio::test]
async fn a_pull_offers_what_the_declarations_choose() {
    for (consumes, schema) in [
        (Some(&[TEXT, JSON][..]), json!({"type": "object"})),
        (Some(&[FORM, JSON]), json!({"type": "object"})),
        (None, json!({"type": "object"})),
        (Some(&[JSON]), json!({"type": "string"})),
    ] {
        let api = typed(consumes, schema);
        let pulled = pull(&sdk::source_data(&api, None)).await;
        let result = sdk::result_json(&pulled.result);
        let key = sdk::binding_for(&pulled.result, "/items", "post")
            .unwrap_or_else(|| panic!("{consumes:?}: {result}"));
        let written = &result["additions"]["bindings"][key.as_str()]["data"]["media"];
        assert!(written.is_null(), "{consumes:?}");
        let request = BindingRequest::new(pulled.document.clone(), key.as_str());
        let made = call_request(request, &supplied()).await;
        made.sent(&format!("{consumes:?}"), Some(JSON), Some(BODY));
        let (row, _) = repull(pulled.document, &key).await;
        assert_eq!(row["status"], "current", "{consumes:?}: {row}");
    }
    for (consumes, schema) in [
        (None, json!({"type": "string"})),
        (Some(&[JSON, TEXT][..]), json!({"type": "string"})),
        (Some(&[VENDOR, JSON]), json!({"type": "object"})),
        (Some(&[TEXT, TAR]), json!({"type": "object"})),
    ] {
        let mut api = typed(consumes, schema);
        let pulled = pull(&sdk::source_data(&api, None)).await;
        let result = sdk::result_json(&pulled.result);
        let omitted = &result["report"]["omitted"][0];
        let code = format!("openbindings.openapi.{UNCHOSEN}");
        assert_eq!(omitted["reasonCode"], code.as_str(), "{omitted}");
        for entry in consumes.into_iter().flatten() {
            assert!(omitted["message"].as_str().unwrap().contains(entry));
        }
        // A refresh chooses none for a binding without `media` either, and keeps the author's.
        for (media, status) in [(None, "unassessed"), (Some(JSON), "current")] {
            if media.is_some() && consumes.is_some_and(|c| !c.contains(&JSON)) {
                continue;
            }
            for required in [true, false] {
                api["paths"]["/items"]["post"]["parameters"][1]["required"] = json!(required);
                let (row, _) = repull(stored(&api, &data("post", media)), sdk::BINDING).await;
                let written = &row["proposal"]["data"]["media"];
                assert!(written.is_null() || written.as_str() == media, "{row}");
                if media.is_none() {
                    assert_eq!(row["status"], status, "{consumes:?}: {row}");
                }
            }
        }
    }
}

/// A body goes under an entry listed twice, which counts once, and beside one that is no media
/// type, which counts for nothing (OA20-027).
#[tokio::test]
async fn a_repeated_or_malformed_entry_leaves_the_others_as_they_are() {
    for consumes in [[JSON, JSON], [JSON, "not a type"]] {
        let api = api("post", Some(&consumes), true);
        let case = format!("{consumes:?}");
        let data = data("post", None);
        call(&api, &data, &supplied())
            .await
            .sent(&case, Some(JSON), Some(BODY));
        let pulled = pull(&sdk::source_data(&api, None)).await;
        assert_eq!(sdk::added(&pulled.result).len(), 1, "{case}");
    }
}

/// An optional body that only a form's type could carry, or whose type stays open, leaves the
/// operation usable without it.
#[tokio::test]
async fn an_unsendable_optional_body_leaves_the_operation_usable_without_it() {
    for (method, consumes, why, code) in [
        ("post", vec![FORM], "formData", UNSENDABLE),
        ("delete", vec![FORM, MULTIPART], "formData", UNSENDABLE),
        (
            "patch",
            vec![TAR, TEXT],
            "the binding's media must name a concrete type",
            UNCHOSEN,
        ),
        (
            "patch",
            vec![VENDOR, "*/*"],
            "the binding's media must name a concrete type",
            UNCHOSEN,
        ),
    ] {
        let case = format!("{method} {consumes:?}");
        let optional = api(method, Some(&consumes), false);
        offered_without_its_body(&optional, method, why, &case).await;
        let data = data(method, None);
        call(&optional, &data, "{}").await.sent(&case, None, None);
        call(&optional, &data, &supplied())
            .await
            .refused(&case, code);
        let required = api(method, Some(&consumes), true);
        let pulled = pull(&sdk::source_data(&required, None)).await;
        assert!(sdk::added(&pulled.result).is_empty(), "{case}");
        let code = match code {
            UNSENDABLE => "request-body-form-excluded",
            code => code,
        };
        let omitted = &sdk::result_json(&pulled.result)["report"]["omitted"][0]["reasonCode"];
        assert_eq!(omitted, &format!("openbindings.openapi.{code}"), "{case}");
        call(&required, &data, &supplied())
            .await
            .refused(&case, code);
    }
    // A PATCH whose one type stands beside a form's has only that format.
    call(
        &api("patch", Some(&[VENDOR, FORM]), true),
        &data("patch", None),
        &supplied(),
    )
    .await
    .sent("patch beside a form", Some(VENDOR), Some(BODY));
}

/// Where every entry is text that is no media type, a body has no type, and the operation stays
/// usable without one.
#[tokio::test]
async fn malformed_consumes_refuses_only_a_body() {
    let malformed = api("post", Some(&["not a type"]), false);
    let data = data("post", None);
    call(&malformed, &data, "{}")
        .await
        .sent("no body", None, None);
    call(&malformed, &data, &supplied())
        .await
        .refused("no media", UNCHOSEN);
    // A type the binding names is the body's, since the one entry says none (OA31-033).
    for method in ["post", "patch"] {
        for required in [false, true] {
            let malformed = api(method, Some(&["json"]), required);
            let case = format!("{method}, required {required}");
            for media in [JSON, VENDOR] {
                let chosen = self::data(method, Some(media));
                call(&malformed, &chosen, &supplied())
                    .await
                    .sent(&case, Some(media), Some(BODY));
            }
            // A form's type never carries a body (OA20-030).
            let form = self::data(method, Some(FORM));
            call(&malformed, &form, &supplied())
                .await
                .refused(&case, UNSENDABLE);
        }
    }
}

/// The refusal names the entries and the `consumes` that holds them, for one and for several.
#[tokio::test]
async fn a_refusal_names_the_malformed_entries_and_their_place() {
    for (method, consumes, inherited) in [
        ("post", &["json"][..], false),
        ("post", &["json", "xml"], false),
        ("post", &["json"], true),
        ("patch", &["json", "xml"], true),
    ] {
        for required in [false, true] {
            let mut api = api(method, Some(consumes), required);
            if inherited {
                let operation = api["paths"]["/items"][method].as_object_mut().unwrap();
                operation.remove("consumes");
                api["consumes"] = json!(consumes);
            }
            let place = match inherited {
                true => "/consumes".to_owned(),
                false => format!("/paths/~1items/{method}/consumes"),
            };
            let case = format!("{method} {consumes:?} required {required}");
            let request = BindingRequest::new(stored(&api, &data(method, None)), sdk::BINDING);
            let seen = Seen::default();
            let provider = OpenApi::default().with_transport(host(seen.clone()));
            let (result, why) = sdk::diagnosed(&provider, request, &[&supplied()]).await;
            assert!(result.is_err() && seen.borrow().is_empty(), "{case}");
            let why = why.unwrap_or_else(|| panic!("{case}: no reason"));
            let why = sdk::openapi(&why);
            assert_eq!(
                why.class().map(|c| c.as_str()),
                Some("unusable"),
                "{case}: {why}"
            );
            let said = why.to_string();
            assert!(
                said.contains(&format!("consumes at {place:?} ")),
                "{case}: {said}"
            );
            assert!(
                consumes
                    .iter()
                    .all(|entry| said.contains(&format!("{entry:?}"))),
                "{case}: {said}"
            );
            assert!(!said.contains("request content key"), "{case}: {said}");
            let refusal = why.refusal().unwrap();
            assert!(
                !refusal.remedy().target().contains("requestBody"),
                "{case}: {said}"
            );
            // An optional body stays omissible.
            if !required {
                call(&api, &data(method, None), "{}")
                    .await
                    .sent(&case, None, None);
            }
        }
    }
}

/// Nine operations of the unmodified Moby v1.47 description with an optional body: path,
/// input for the required parameters, a body, and what a call giving that body sends without
/// `media`, or the refusal. `/build` declares octets and a `Content-Type` parameter that
/// admits only a tar.
const MOBY: [(&str, &str, &str, Outcome); 9] = [
    ("/build", "{}", r#""e30=""#, Err(UNSENDABLE)),
    ("/images/create", "{}", r#""e30=""#, Err(UNCHOSEN)),
    ("/images/load", "{}", r#""e30=""#, Ok((TAR, "{}"))),
    (
        "/plugins/create",
        r#"{"query":{"name":"n"}}"#,
        r#""e30=""#,
        Ok((TAR, "{}")),
    ),
    (
        "/plugins/pull",
        r#"{"query":{"remote":"r"}}"#,
        "[]",
        Ok((JSON, "[]")),
    ),
    (
        "/plugins/{name}/upgrade",
        r#"{"path":{"name":"n"},"query":{"remote":"r"}}"#,
        "[]",
        Ok((JSON, "[]")),
    ),
    (
        "/nodes/{id}/update",
        r#"{"path":{"id":"i"},"query":{"version":7}}"#,
        "{}",
        Ok((JSON, "{}")),
    ),
    (
        "/secrets/{id}/update",
        r#"{"path":{"id":"i"},"query":{"version":7}}"#,
        "{}",
        Ok((JSON, "{}")),
    ),
    (
        "/configs/{id}/update",
        r#"{"path":{"id":"i"},"query":{"version":7}}"#,
        "{}",
        Ok((JSON, "{}")),
    ),
];

/// The text of a publisher original in `ORIGINALS`.
fn original(name: &str) -> String {
    let directory = std::env::var("ORIGINALS").unwrap();
    std::fs::read_to_string(std::path::Path::new(&directory).join(name)).unwrap()
}

#[tokio::test]
#[ignore = "requires the publisher original moby.yaml in ORIGINALS"]
async fn moby_operations_work_with_and_without_their_optional_body() {
    let source = json!({"document": original("moby.yaml")}).to_string();
    let pulled = pull(&source).await;
    let context = json!({"server": {"baseUrl": "https://chosen.example/v1.47"}});
    for (path, input, body, expected) in MOBY {
        let native = |media: Option<&str>| {
            let mut data = json!({"path": path, "method": "post"});
            if let Some(media) = media {
                data["media"] = json!(media);
            }
            sdk::request(KIND_20, &source, &data, Some(&context))
        };
        assert!(
            matches!(preflight(&native(None)), Preflight::Ready),
            "{path}"
        );
        call_request(native(None), input)
            .await
            .sent(path, None, None);
        let mut with_body: Value = serde_json_compat::from_str(input).unwrap();
        with_body["body"] = serde_json_compat::from_str(body).unwrap();
        let with_body = with_body.to_string();
        let made = call_request(native(None), &with_body).await;
        match expected {
            Ok((media, content)) => made.sent(path, Some(media), Some(content)),
            Err(code) => made.refused(path, code),
        }
        if expected == Err(UNCHOSEN) {
            let elected = call_request(native(Some(TEXT)), &with_body).await;
            elected.sent(path, Some(TEXT), Some("e30="));
        }
        let key = sdk::binding_for(&pulled.result, path, "post")
            .unwrap_or_else(|| panic!("{path} is proposed"));
        let (row, _) = repull(pulled.document.clone(), &key).await;
        assert_eq!(row["status"], "current", "{row}");
    }
}
