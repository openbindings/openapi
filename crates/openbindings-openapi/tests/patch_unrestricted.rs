//! A Swagger 2.0 PATCH body whose effective `consumes` is absent or empty, under
//! first-party decision PD-1. The body follows the rule for a sole `*/*`. A supplied body
//! waits for the binding's concrete `media` and nothing is sent without it. An explicit
//! `media`, JSON Patch and Merge Patch among them, is sent as written. An omitted optional
//! body is sent without `Content-Type`. The body parameter's schema still applies, and a
//! refresh projects it as it does under a declared sole `*/*`. A form `media` is refused
//! before any request, since a body is never written as a form. A pull
//! explains the missing media, and a refresh keeps an explicit `media`. Other methods send
//! the body as JSON, a stray `content` object is ignored, and a `consumes` that is not an
//! array keeps its refusal. Each
//! call drives a real provider over the recording host, so what would reach the wire is
//! observed and nothing leaves the process.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::ConformantDocument;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, host};

const TARGET: &str = "https://patch.example.test/items";
/// The operation's pointer in the description.
const POINTER: &str = "/paths/~1items/patch";
const JSON: &str = "application/json";
const JSON_PATCH: &str = "application/json-patch+json";
const MERGE: &str = "application/merge-patch+json";
/// `MERGE` as an author may spell it.
const MERGE_SPELLED: &str = "APPLICATION/Merge-Patch+JSON";
const MERGE_DOC: &str = r#"{"a":1.50,"gone":null}"#;
const PATCH_DOC: &str = r#"[{"op":"remove","path":"/a"}]"#;
/// A body that sets the property the body schema declares `readOnly`.
const READ_ONLY_DOC: &str = r#"{"id":"x"}"#;
const UNCHOSEN: &str = "request-media-unchosen";
const UNCHOSEN_REASON: &str = "openbindings.openapi.request-media-unchosen";
const UNMATCHED_REASON: &str = "openbindings.openapi.media-unmatched";
/// What the adapter says of the missing media.
const MISSING: &str = "Swagger consumes names no media type for the PATCH request body";

/// Where the effective `consumes` comes from.
#[derive(Clone, Copy, Debug)]
enum Consumes {
    /// Neither the document nor the operation declares one.
    Absent,
    /// The operation clears the document's `[application/json]`.
    OperationCleared,
    /// The document declares an empty list and the operation none.
    DocumentCleared,
}
const CONSUMES: [Consumes; 3] = [
    Consumes::Absent,
    Consumes::OperationCleared,
    Consumes::DocumentCleared,
];

/// A description whose one operation, `method` at `/items`, has a body parameter whose
/// schema declares `id` readOnly, and an effective `consumes` from `consumes`.
fn description(consumes: Consumes, method: &str, required: bool) -> Value {
    let schema = json!({
        "type": "object",
        "properties": {"id": {"type": "string", "readOnly": true}}
    });
    let mut api = json!({
        "swagger": "2.0",
        "info": {"title": "Patch without consumes", "version": "1"},
        "host": "patch.example.test",
        "schemes": ["https"],
        "paths": {"/items": {method: {
            "operationId": "item",
            "parameters": [
                {"name": "body", "in": "body", "required": required, "schema": schema}
            ],
            "responses": {"204": {"description": "done"}}
        }}}
    });
    match consumes {
        Consumes::Absent => {}
        Consumes::OperationCleared => {
            api["consumes"] = json!([JSON]);
            api["paths"]["/items"][method]["consumes"] = json!([]);
        }
        Consumes::DocumentCleared => api["consumes"] = json!([]),
    }
    api
}

/// `api` with the body parameter's schema moved to `definitions` and referenced there.
fn referenced(mut api: Value) -> Value {
    let parameter = &mut api["paths"]["/items"]["patch"]["parameters"][0];
    let schema = parameter["schema"].take();
    parameter["schema"] = json!({"$ref": "#/definitions/Item"});
    api["definitions"] = json!({"Item": schema});
    api
}

/// `api` with the PATCH operation consuming a sole `*/*` as written.
fn wildcard(mut api: Value) -> Value {
    api["paths"]["/items"]["patch"]["consumes"] = json!(["*/*"]);
    api
}

/// Binding data placing `payload` as the body, with `media` when one is given.
fn binding(method: &str, media: Option<&str>) -> Value {
    let mut data = json!({"path": "/items", "method": method, "input": {"body": "payload"}});
    if let Some(media) = media {
        data["media"] = json!(media);
    }
    data
}

/// The payload text for a body sent under `media`, which reaches the wire as written.
fn payload(media: &str) -> &'static str {
    if media.eq_ignore_ascii_case(JSON_PATCH) {
        PATCH_DOC
    } else {
        MERGE_DOC
    }
}

fn input(payload: &str) -> String {
    format!(r#"{{"payload":{payload}}}"#)
}

/// What one call did. The refusal code is the adapter's when it reported one, and `sent`
/// holds every request that reached the transport.
#[derive(Debug)]
struct Call {
    completed: bool,
    refusal: Option<String>,
    error: Option<String>,
    sent: Vec<Wire>,
}
impl Call {
    /// Check that the call completed after one `method` request to the target with exactly
    /// this content type and body. Only a `content-length` giving the body's length may
    /// stand beside the content type.
    fn sent(&self, case: &str, method: &str, media: Option<&str>, body: Option<&str>) {
        assert!(self.completed, "{case}: {self:?}");
        assert_eq!(self.sent.len(), 1, "{case}: {self:?}");
        let wire = &self.sent[0];
        assert_eq!(wire.method, method.to_ascii_uppercase(), "{case}");
        assert_eq!(wire.target, TARGET, "{case}");
        assert_eq!(wire.body.as_deref(), body, "{case}");
        let length = body.map_or(0, str::len).to_string();
        let mut headers = vec![];
        for (name, value) in &wire.headers {
            if name == "content-length" {
                assert_eq!(value, &length, "{case}");
            } else {
                headers.push((name.as_str(), value.as_str()));
            }
        }
        let expected: Vec<_> = media.into_iter().map(|m| ("content-type", m)).collect();
        assert_eq!(headers, expected, "{case}");
    }
    /// Check that the call was refused before any request, and return the refusal code.
    fn refused(&self, case: &str) -> &str {
        assert!(!self.completed && self.sent.is_empty(), "{case}: {self:?}");
        assert_eq!(
            self.error.as_deref(),
            Some("ERR_REFUSED"),
            "{case}: {self:?}"
        );
        match &self.refusal {
            Some(code) => code,
            None => panic!("{case}: no refusal reported in {self:?}"),
        }
    }
}

async fn call(api: &Value, data: &Value, input: &str) -> Call {
    let request = sdk::request(KIND_20, &sdk::source_data(api, None), data, None);
    call_request(request, input).await
}

async fn call_request(request: BindingRequest, input: &str) -> Call {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .map(|refusal| refusal.code().to_owned());
    let error = result.as_ref().err().map(|error| error.code().to_owned());
    let sent = seen.borrow().clone();
    Call {
        completed: result.is_ok(),
        refusal,
        error,
        sent,
    }
}

/// A checked pull of `api` into a document holding only its source.
async fn pull(api: &Value) -> sdk::Pulled {
    let provider = OpenApi::default();
    let data = sdk::source_data(api, None);
    let pulled = sdk::pull_new(&provider, KIND_20, &data).await;
    pulled.unwrap_or_else(|_| panic!("the pull completes"))
}

/// A checked pull of `document`'s source, with the result as JSON.
async fn repull(document: ConformantDocument) -> (Value, sdk::Pulled) {
    let provider = OpenApi::default();
    let pulled = sdk::pull_document(&provider, document, sdk::SOURCE).await;
    let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
    (sdk::result_json(&pulled.result), pulled)
}

/// A document whose one binding is authored for the PATCH of `api`, with `media` when one
/// is given.
fn authored(api: &Value, media: Option<&str>) -> ConformantDocument {
    let source = sdk::source_data(api, None);
    let data = binding("patch", media).to_string();
    sdk::document(KIND_20, Some(&source), Some(&data))
}

/// The report's entry for the authored binding.
fn existing(result: &Value) -> &Value {
    let entries = result["report"]["existing"].as_array().unwrap();
    let entry = entries.iter().find(|e| e["binding"] == sdk::BINDING);
    entry.expect("an existing entry for the binding")
}

/// The authored binding's data as `document` holds it.
fn held(document: &ConformantDocument) -> Value {
    let text = document.value().text();
    let parsed: Value = serde_json_compat::from_str(&text).unwrap();
    parsed["bindings"][sdk::BINDING]["data"].clone()
}

/// The binding data once a refresh applies `row` to `data`. A proposal replaces the data
/// only where it carries `data`, so one that changes the operation alone leaves it as held.
fn applied<'a>(row: &'a Value, data: &'a Value) -> &'a Value {
    row["proposal"].get("data").unwrap_or(data)
}

#[tokio::test]
async fn a_supplied_body_waits_for_media_and_an_omitted_one_goes_without() {
    for consumes in CONSUMES {
        for required in [true, false] {
            let case = format!("{consumes:?} required={required}");
            let api = description(consumes, "patch", required);
            let unchosen = binding("patch", None);
            let refused = call(&api, &unchosen, &input(MERGE_DOC)).await;
            let code = refused.refused(&case);
            if required {
                assert_eq!(code, UNCHOSEN, "{case}");
                continue;
            }
            call(&api, &unchosen, "{}")
                .await
                .sent(&case, "patch", None, None);
        }
    }
}

#[tokio::test]
async fn an_explicit_media_is_sent_as_written() {
    for consumes in CONSUMES {
        for required in [true, false] {
            let api = description(consumes, "patch", required);
            for media in [MERGE, MERGE_SPELLED, JSON_PATCH, JSON] {
                let case = format!("{consumes:?} required={required} {media}");
                let chosen = binding("patch", Some(media));
                let body = payload(media);
                call(&api, &chosen, &input(body)).await.sent(
                    &case,
                    "patch",
                    Some(media),
                    Some(body),
                );
                if !required {
                    call(&api, &chosen, "{}")
                        .await
                        .sent(&case, "patch", None, None);
                }
            }
        }
    }
}

#[tokio::test]
async fn a_media_that_names_no_concrete_type_is_refused_before_any_request() {
    for consumes in CONSUMES {
        for required in [true, false] {
            let api = description(consumes, "patch", required);
            for media in ["*/*", "application/*", "json"] {
                let case = format!("{consumes:?} required={required} {media}");
                call(&api, &binding("patch", Some(media)), &input(MERGE_DOC))
                    .await
                    .refused(&case);
            }
        }
    }
}

#[tokio::test]
async fn the_body_parameter_schema_still_applies() {
    for consumes in CONSUMES {
        let case = format!("{consumes:?}");
        let api = description(consumes, "patch", true);
        let result = call(&api, &binding("patch", Some(MERGE)), &input(READ_ONLY_DOC)).await;
        assert_eq!(result.refused(&case), "body-unsendable", "{case}");
    }
}

#[tokio::test]
async fn a_pull_explains_the_missing_media_and_writes_no_type() {
    for consumes in CONSUMES {
        for required in [true, false] {
            let case = format!("{consumes:?} required={required}");
            let api = description(consumes, "patch", required);
            let pulled = pull(&api).await;
            assert_eq!(pulled.targets(), 1, "{case}");
            let result = sdk::result_json(&pulled.result);
            let Some(key) = sdk::binding_for(&pulled.result, "/items", "patch") else {
                assert!(required, "{case}: {result}");
                let omitted = result["report"]["omitted"].as_array().unwrap();
                let entry = omitted.iter().find(|e| e["details"]["target"] == POINTER);
                let entry = entry.expect("the operation is reported");
                assert_eq!(entry["reasonCode"], UNCHOSEN_REASON, "{case}: {entry}");
                assert!(entry.to_string().contains("/media"), "{case}: {entry}");
                continue;
            };
            assert!(!required, "{case}: {}", result["additions"]);
            let data = &result["additions"]["bindings"][key.as_str()]["data"];
            assert!(data.get("media").is_none(), "{case}: {data}");
            assert!(data["input"].get("body").is_none(), "{case}: {data}");
            assert!(result.to_string().contains(MISSING), "{case}: {result}");
            let request = BindingRequest::new(pulled.document.clone(), key);
            call_request(request, "{}")
                .await
                .sent(&case, "patch", None, None);
        }
    }
}

#[tokio::test]
async fn refresh_keeps_an_explicit_media_and_leaves_an_open_one_to_the_author() {
    for consumes in CONSUMES {
        for required in [true, false] {
            let case = format!("{consumes:?} required={required}");
            let api = description(consumes, "patch", required);
            let elected = authored(&api, Some(MERGE));
            let (checked, after) = repull(elected.clone()).await;
            let row = existing(&checked);
            assert_ne!(row["reasonCode"], UNCHOSEN_REASON, "{case}: {row}");
            assert_ne!(row["reasonCode"], UNMATCHED_REASON, "{case}: {row}");
            assert_eq!(
                applied(row, &held(&elected))["media"],
                MERGE,
                "{case}: {row}"
            );
            assert_eq!(held(&after.document)["media"], MERGE, "{case}");
            let request = BindingRequest::new(elected, sdk::BINDING);
            call_request(request, &input(MERGE_DOC)).await.sent(
                &case,
                "patch",
                Some(MERGE),
                Some(MERGE_DOC),
            );

            let open = authored(&api, None);
            let (checked, after) = repull(open.clone()).await;
            let row = existing(&checked);
            assert_ne!(row["status"], "current", "{case}: {row}");
            assert_eq!(row["reasonCode"], UNCHOSEN_REASON, "{case}: {row}");
            assert!(
                applied(row, &held(&open)).get("media").is_none(),
                "{case}: {row}"
            );
            assert!(held(&after.document).get("media").is_none(), "{case}");
            let request = BindingRequest::new(open, sdk::BINDING);
            call_request(request, &input(MERGE_DOC))
                .await
                .refused(&case);
        }
    }
}

#[tokio::test]
async fn a_refresh_projects_the_body_schema_as_a_sole_wildcard_does() {
    for consumes in CONSUMES {
        for required in [true, false] {
            for inline in [true, false] {
                let case = format!("{consumes:?} required={required} inline={inline}");
                let mut api = description(consumes, "patch", required);
                if !inline {
                    api = referenced(api);
                }
                let (open, _) = repull(authored(&api, Some(MERGE))).await;
                let (declared, _) = repull(authored(&wildcard(api), Some(MERGE))).await;
                let (row, expected) = (existing(&open), existing(&declared));
                let payload = &row["proposal"]["input"]["properties"]["payload"];
                assert!(
                    payload.as_object().is_some_and(|p| !p.is_empty()),
                    "{case}: {row}"
                );
                assert_eq!(row["proposal"], expected["proposal"], "{case}");
                assert_eq!(row["status"], expected["status"], "{case}");
                assert_eq!(row["reasonCode"], expected["reasonCode"], "{case}");
                assert_eq!(open["additions"], declared["additions"], "{case}");
            }
        }
    }
}

#[tokio::test]
async fn a_form_media_is_refused_before_any_request() {
    for consumes in CONSUMES {
        for required in [true, false] {
            let api = description(consumes, "patch", required);
            for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
                let case = format!("{consumes:?} required={required} {media}");
                let chosen = binding("patch", Some(media));
                let result = call(&api, &chosen, &input(r#"{"name":"x"}"#)).await;
                assert_eq!(result.refused(&case), "body-unsendable", "{case}");
                if !required {
                    call(&api, &chosen, "{}")
                        .await
                        .sent(&case, "patch", None, None);
                }
            }
        }
    }
}

#[tokio::test]
async fn other_methods_go_as_json_and_a_malformed_consumes_stays_refused() {
    for consumes in CONSUMES {
        for method in ["post", "put"] {
            let api = description(consumes, method, true);
            for (media, sent) in [(None, JSON), (Some(MERGE), MERGE)] {
                let case = format!("{consumes:?} {method} {media:?}");
                call(&api, &binding(method, media), &input(MERGE_DOC))
                    .await
                    .sent(&case, method, Some(sent), Some(MERGE_DOC));
            }
        }
        // A stray content object on the body parameter is no consumes.
        let mut api = description(consumes, "patch", false);
        api["paths"]["/items"]["patch"]["parameters"][0]["content"] = json!({MERGE: {}});
        let case = format!("{consumes:?} content");
        let result = call(&api, &binding("patch", None), &input(MERGE_DOC)).await;
        assert_eq!(result.refused(&case), UNCHOSEN, "{case}");
        call(&api, &binding("patch", Some(JSON)), &input(MERGE_DOC))
            .await
            .sent(&case, "patch", Some(JSON), Some(MERGE_DOC));
    }
    // A consumes that is not an array declares nothing to read as `*/*`.
    let mut api = description(Consumes::Absent, "patch", false);
    api["paths"]["/items"]["patch"]["consumes"] = json!(MERGE);
    for media in [None, Some(MERGE)] {
        let case = format!("consumes string {media:?}");
        let result = call(&api, &binding("patch", media), &input(MERGE_DOC)).await;
        assert!(
            !result.completed && result.sent.is_empty(),
            "{case}: {result:?}"
        );
    }
}
