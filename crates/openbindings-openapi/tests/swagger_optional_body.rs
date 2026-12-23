//! An optional Swagger 2.0 body the preview cannot choose or encode. The operation stays
//! usable without it, with no body and no `Content-Type`, and only a supplied body is
//! refused, before any request. Under mixed `consumes` a binding's JSON `media` elects a
//! declared JSON entry. A required body under the same declarations keeps its refusals. Each
//! case covers a fresh pull, a stored binding, a preflight and a call over a recording host.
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
const UNIMPLEMENTED: &str = "swagger-profile-unimplemented";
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
    said: String,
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
        said: refusal.map(ToString::to_string).unwrap_or_default(),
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

/// Declarations the preview can send no body under. The PATCH ones are lists that stay
/// refused whatever `media` says.
fn unsendable() -> Vec<(&'static str, Option<Vec<&'static str>>)> {
    let mut cases = vec![];
    for method in ["post", "put", "delete"] {
        for consumes in [
            None,
            Some(vec![]),
            Some(vec![TAR]),
            Some(vec![TEXT, "application/octet-stream"]),
            Some(vec![FORM]),
            Some(vec!["application/*"]),
            Some(vec![TEXT_JSON, TEXT]),
        ] {
            cases.push((method, consumes));
        }
    }
    for consumes in [vec![TAR, TEXT], vec![VENDOR, "*/*"], vec![VENDOR, FORM]] {
        cases.push(("patch", Some(consumes)));
    }
    cases
}

#[tokio::test]
async fn an_unsendable_optional_body_leaves_the_operation_usable_without_it() {
    for (method, consumes) in unsendable() {
        let case = format!("{method} {consumes:?}");
        let api = api(method, consumes.as_deref(), false);
        offered_without_its_body(&api, method, "preview cannot send", &case).await;
        // A stored binding that places the body works without it, whatever its media.
        for media in [None, Some(JSON), Some(TAR)] {
            let case = format!("{case} media={media:?}");
            let data = data(method, media);
            let request = BindingRequest::new(stored(&api, &data), sdk::BINDING);
            assert!(matches!(preflight(&request), Preflight::Ready), "{case}");
            call_request(request, "{}").await.sent(&case, None, None);
            let refused = call(&api, &data, &supplied()).await;
            refused.refused(&case, UNIMPLEMENTED);
            assert!(
                refused.said.contains("preview cannot send"),
                "{case}: {refused:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_constant_unsendable_body_is_refused_by_preflight_and_call() {
    for (method, consumes) in unsendable() {
        let case = format!("{method} {consumes:?}");
        let api = api(method, consumes.as_deref(), false);
        let data = json!({"path": "/items", "method": method, "input": {"body": {"const": {}}}});
        let request = BindingRequest::new(stored(&api, &data), sdk::BINDING);
        let Preflight::Refused(why) = preflight(&request) else {
            panic!("{case}: the preflight does not refuse")
        };
        assert_eq!(why.code(), UNIMPLEMENTED, "{case}");
        call_request(request, "{}")
            .await
            .refused(&case, UNIMPLEMENTED);
    }
}

#[tokio::test]
async fn a_refresh_keeps_an_authored_body_the_preview_cannot_send() {
    for (method, consumes) in unsendable() {
        for media in [None, Some(JSON)] {
            let case = format!("{method} {consumes:?} media={media:?}");
            let api = api(method, consumes.as_deref(), false);
            let held = stored(&api, &data(method, media));
            let (row, after) = repull(held.clone(), sdk::BINDING).await;
            assert_eq!(row["status"], "unassessed", "{case}: {row}");
            assert_eq!(
                row["reasonCode"],
                format!("openbindings.openapi.{UNIMPLEMENTED}"),
                "{case}: {row}"
            );
            assert!(row.get("proposal").is_none(), "{case}: {row}");
            assert_eq!(after.value().text(), held.value().text(), "{case}");
        }
    }
}

/// Mixed lists with a JSON entry, each with a JSON type it declares.
const MIXED: [(&[&str], &str); 6] = [
    (&[JSON, TEXT], JSON),
    (&[TEXT, JSON], JSON),
    (&[VENDOR, TAR], VENDOR),
    (&[JSON, FORM, "multipart/form-data"], JSON),
    (&[JSON, "*/*"], JSON),
    (&[TEXT_JSON, JSON, TEXT], JSON),
];

#[tokio::test]
async fn explicit_media_elects_a_declared_json_entry_for_an_optional_body() {
    for method in ["post", "put"] {
        for (consumes, media) in MIXED {
            let case = format!("{method} {consumes:?}");
            let api = api(method, Some(consumes), false);
            // Pull offers the operation without the body and names the missing choice.
            offered_without_its_body(&api, method, "Set the binding's media", &case).await;
            // Without a choice only a supplied body is refused.
            let open = data(method, None);
            call(&api, &open, "{}").await.sent(&case, None, None);
            call(&api, &open, &supplied())
                .await
                .refused(&case, UNCHOSEN);
            let (row, _) = repull(stored(&api, &open), sdk::BINDING).await;
            assert_eq!(row["status"], "unassessed", "{case}: {row}");
            assert!(row.get("proposal").is_none(), "{case}: {row}");
            // The JSON entry is sent as named, and a refresh keeps it.
            let elected = data(method, Some(media));
            let request = BindingRequest::new(stored(&api, &elected), sdk::BINDING);
            assert!(matches!(preflight(&request), Preflight::Ready), "{case}");
            call(&api, &elected, &supplied())
                .await
                .sent(&case, Some(media), Some(BODY));
            call(&api, &elected, "{}").await.sent(&case, None, None);
            let (row, after) = repull(stored(&api, &elected), sdk::BINDING).await;
            assert_ne!(row["status"], "unassessed", "{case}: {row}");
            let kept: Value = serde_json_compat::from_str(&after.value().text()).unwrap();
            assert_eq!(
                kept["bindings"][sdk::BINDING]["data"]["media"],
                media,
                "{case}: {row}"
            );
            // Any other declared type refuses only a supplied body, and names itself.
            for other in consumes
                .iter()
                .filter(|other| !other.contains('*') && **other != media)
            {
                let case = format!("{case} media={other}");
                let data = data(method, Some(other));
                call(&api, &data, "{}").await.sent(&case, None, None);
                let refused = call(&api, &data, &supplied()).await;
                refused.refused(&case, UNIMPLEMENTED);
                assert!(refused.said.contains(other), "{case}: {refused:?}");
            }
        }
    }
    // A type only the range beside the JSON entry admits is not a declared entry.
    let api = api("post", Some(&[JSON, "*/*"]), false);
    call(&api, &data("post", Some(VENDOR)), &supplied())
        .await
        .refused("a type under the range", UNIMPLEMENTED);
}

#[tokio::test]
async fn a_required_body_keeps_its_refusals() {
    for (method, consumes) in unsendable() {
        let case = format!("{method} {consumes:?}");
        let api = api(method, consumes.as_deref(), true);
        let pulled = pull(&sdk::source_data(&api, None)).await;
        assert!(sdk::added(&pulled.result).is_empty(), "{case}");
        for input in ["{}", &supplied()] {
            // A required body can still be sent as `text/json`, so it asks for the choice.
            let code = match &consumes {
                Some(consumes) if consumes.contains(&TEXT_JSON) => UNCHOSEN,
                _ => UNIMPLEMENTED,
            };
            call(&api, &data(method, None), input)
                .await
                .refused(&case, code);
        }
    }
    for (consumes, code) in [
        (vec![JSON, TEXT], UNCHOSEN),
        (vec![JSON, FORM], UNIMPLEMENTED),
        (vec![JSON, "*/*"], UNIMPLEMENTED),
    ] {
        let api = api("post", Some(&consumes), true);
        for input in ["{}", &supplied()] {
            call(&api, &data("post", None), input)
                .await
                .refused(&format!("{consumes:?}"), code);
        }
    }
}

/// Form fields are another feature, and an operation declaring them stays refused. So does
/// one whose `consumes` holds text that is no media type, which the client does not describe.
#[tokio::test]
async fn form_fields_and_malformed_consumes_stay_refused() {
    let malformed = api("post", Some(&[JSON, "not a type"]), false);
    let pulled = pull(&sdk::source_data(&malformed, None)).await;
    assert!(sdk::added(&pulled.result).is_empty());
    for input in ["{}", &supplied()] {
        let result = call(&malformed, &data("post", Some(JSON)), input).await;
        assert!(!result.completed && result.sent.is_empty(), "{result:?}");
    }
    let mut api = api("post", Some(&[FORM]), false);
    api["paths"]["/items"]["post"]["parameters"][1] =
        json!({"name": "f", "in": "formData", "type": "string"});
    let pulled = pull(&sdk::source_data(&api, None)).await;
    assert!(sdk::added(&pulled.result).is_empty());
    let data = json!({"path": "/items", "method": "post"});
    call(&api, &data, "{}")
        .await
        .refused("optional formData", UNIMPLEMENTED);
}

/// The nine operations of the unmodified Moby v1.47 description whose optional body once
/// refused every call: path, input for the required parameters, and whether JSON is offered.
const MOBY: [(&str, &str, bool); 9] = [
    ("/build", "{}", false),
    ("/images/create", "{}", false),
    ("/images/load", "{}", false),
    ("/plugins/create", r#"{"query":{"name":"n"}}"#, false),
    ("/plugins/pull", r#"{"query":{"remote":"r"}}"#, true),
    (
        "/plugins/{name}/upgrade",
        r#"{"path":{"name":"n"},"query":{"remote":"r"}}"#,
        true,
    ),
    (
        "/nodes/{id}/update",
        r#"{"path":{"id":"i"},"query":{"version":7}}"#,
        true,
    ),
    (
        "/secrets/{id}/update",
        r#"{"path":{"id":"i"},"query":{"version":7}}"#,
        true,
    ),
    (
        "/configs/{id}/update",
        r#"{"path":{"id":"i"},"query":{"version":7}}"#,
        true,
    ),
];

/// The text of a publisher original in `ORIGINALS`.
fn original(name: &str) -> String {
    let directory = std::env::var("ORIGINALS").unwrap();
    std::fs::read_to_string(std::path::Path::new(&directory).join(name)).unwrap()
}

#[tokio::test]
#[ignore = "requires the publisher original moby.yaml in ORIGINALS"]
async fn moby_operations_work_without_their_optional_body() {
    let source = json!({"document": original("moby.yaml")}).to_string();
    let pulled = pull(&source).await;
    let context = json!({"server": {"baseUrl": "https://chosen.example/v1.47"}});
    let mut keys = vec![];
    for (path, input, json_offered) in MOBY {
        let native = |media: Option<&str>| {
            let mut data = json!({"path": path, "method": "post"});
            if let Some(media) = media {
                data["media"] = json!(media);
            }
            sdk::request(KIND_20, &source, &data, Some(&context))
        };
        let key = sdk::binding_for(&pulled.result, path, "post");
        let bodiless = call_request(native(None), input).await;
        println!(
            "{path}: proposed={} bodiless={} {}",
            key.is_some(),
            bodiless.completed,
            bodiless.said
        );
        // Its comma-joined `changes` array is a separate limit of the preview.
        if path == "/images/create" && !bodiless.completed {
            bodiless.refused(path, UNIMPLEMENTED);
            assert!(bodiless.said.contains("arrays"), "{bodiless:?}");
            assert!(key.is_none());
            continue;
        }
        assert!(
            matches!(preflight(&native(None)), Preflight::Ready),
            "{path}"
        );
        bodiless.sent(path, None, None);
        let mut with_body: Value = serde_json_compat::from_str(input).unwrap();
        with_body["body"] = if path.ends_with("/update") {
            json!({"Name": "x"})
        } else if json_offered {
            json!([])
        } else {
            json!("e30=")
        };
        let body = with_body["body"].to_string();
        let with_body = with_body.to_string();
        let code = if json_offered {
            UNCHOSEN
        } else {
            UNIMPLEMENTED
        };
        call_request(native(None), &with_body)
            .await
            .refused(path, code);
        let elected = call_request(native(Some(JSON)), &with_body).await;
        if json_offered {
            elected.sent(path, Some(JSON), Some(&body));
        } else {
            elected.refused(path, UNIMPLEMENTED);
        }
        keys.push(key.unwrap_or_else(|| panic!("{path} is proposed")));
    }
    for key in keys {
        let (row, _) = repull(pulled.document.clone(), &key).await;
        assert_eq!(row["status"], "current", "{row}");
    }
}
