//! PATCH request media under first-party decision PD-1, in the Swagger 2.0 kind and the
//! OpenAPI 3.0, 3.1 and 3.2 kinds. A supplied body is sent under the one concrete type the
//! declarations decide, or under the binding's valid `media` as written. `application/json`
//! beside its alias `text/json` decides `application/json`. A sole `*/*` or `application/*`,
//! JSON Patch beside `text/plain`, and two JSON types that are not aliases, JSON Patch and
//! Merge Patch among them, leave a consequential choice. There a supplied body waits for
//! `media` and nothing is sent. Declaration order decides nothing. An omitted optional body
//! is sent without `Content-Type`. A pull explains an open choice, and a refresh keeps an
//! explicit `media` and reports one the description withdrew. Other methods keep their own
//! rules. Each call drives a real provider over the recording host, so what would reach the
//! wire is observed and nothing leaves the process.
//!
//! Each check runs once per kind, so one kind failing leaves the others' evidence. Where the
//! 3.x kinds resolved a sole range, chose JSON Patch beside text or wrote the first declared
//! type in a pull, the checks are expected to fail until the adapter follows PD-1.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::ConformantDocument;
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire, host};

const ORIGIN: &str = "https://patch.example.test";
const TARGET: &str = "https://patch.example.test/items";
/// The operation's pointer in either description.
const POINTER: &str = "/paths/~1items/patch";
const JSON: &str = "application/json";
const TEXT_JSON: &str = "text/json";
const TEXT: &str = "text/plain";
const JSON_PATCH: &str = "application/json-patch+json";
const MERGE: &str = "application/merge-patch+json";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
/// `MERGE` as an author may spell it.
const MERGE_SPELLED: &str = "APPLICATION/Merge-Patch+JSON";
const MERGE_DOC: &str = r#"{"a":1.50,"gone":null}"#;
const PATCH_DOC: &str = r#"[{"op":"remove","path":"/a"}]"#;
const UNCHOSEN: &str = "request-media-unchosen";
const UNIMPLEMENTED: &str = "swagger-profile-unimplemented";
const UNCHOSEN_REASON: &str = "openbindings.openapi.request-media-unchosen";
const UNMATCHED_REASON: &str = "openbindings.openapi.media-unmatched";

/// A description whose one operation, `method` at `/items`, declares its request body
/// under `media` in the order given.
fn description(version: &str, method: &str, media: &[&str], required: bool) -> Value {
    let responses = json!({"204": {"description": "done"}});
    if version == "2.0" {
        return json!({
            "swagger": "2.0",
            "info": {"title": "Patch authority", "version": "1"},
            "host": "patch.example.test",
            "schemes": ["https"],
            "paths": {"/items": {method: {
                "operationId": "item",
                "consumes": media,
                "parameters": [
                    {"name": "body", "in": "body", "required": required, "schema": {}}
                ],
                "responses": responses
            }}}
        });
    }
    let content: serde_json_compat::Map<String, Value> =
        media.iter().map(|m| ((*m).to_owned(), json!({}))).collect();
    json!({
        "openapi": version,
        "info": {"title": "Patch authority", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "paths": {"/items": {method: {
            "operationId": "item",
            "requestBody": {"required": required, "content": content},
            "responses": responses
        }}}
    })
}

/// Binding data placing `payload` as the body, with `media` when one is given.
fn binding(method: &str, media: Option<&str>) -> Value {
    let mut data = json!({"path": "/items", "method": method, "input": {"body": "payload"}});
    if let Some(media) = media {
        data["media"] = json!(media);
    }
    data
}

/// The payload text for a body sent under `media`, and the body that must reach the wire.
/// Text is the string's own characters. JSON is sent exactly as written.
fn payload(media: &str) -> (&'static str, &'static str) {
    let media = media.to_ascii_lowercase();
    if media.starts_with(TEXT) {
        (r#""x y""#, "x y")
    } else if media.starts_with(JSON_PATCH) {
        (PATCH_DOC, PATCH_DOC)
    } else {
        (MERGE_DOC, MERGE_DOC)
    }
}

fn input(payload: &str) -> String {
    format!(r#"{{"payload":{payload}}}"#)
}

/// Whether the Swagger kind may lack a profile for the declared set. Its body profiles
/// are JSON, so a declared text type is the shape it may refuse outright. These checks
/// accept such a refusal when it comes before any request.
fn profile_may_lack(version: &str, declared: &[&str]) -> bool {
    version == "2.0" && declared.contains(&TEXT)
}

/// Each declared set that leaves a consequential choice open, pairs in both orders.
fn open_sets() -> Vec<Vec<&'static str>> {
    let mut sets = vec![vec!["*/*"], vec!["application/*"]];
    for [one, other] in [
        [JSON_PATCH, MERGE],
        [JSON_PATCH, TEXT],
        [JSON, MERGE],
        [TEXT_JSON, MERGE],
    ] {
        sets.push(vec![one, other]);
        sets.push(vec![other, one]);
    }
    sets
}

/// Each declared set that decides one concrete type, with that type.
fn decided_sets() -> Vec<(Vec<&'static str>, &'static str)> {
    vec![
        (vec![MERGE], MERGE),
        (vec![JSON_PATCH], JSON_PATCH),
        (vec![JSON, TEXT_JSON], JSON),
        (vec![TEXT_JSON, JSON], JSON),
    ]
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

async fn call(kind: &str, api: &Value, data: &Value, input: &str) -> Call {
    let request = sdk::request(kind, &sdk::source_data(api, None), data, None);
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
async fn pull(kind: &str, api: &Value) -> sdk::Pulled {
    let provider = OpenApi::default();
    let data = sdk::source_data(api, None);
    let pulled = sdk::pull_new(&provider, kind, &data).await;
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
fn authored(kind: &str, api: &Value, media: Option<&str>) -> ConformantDocument {
    let source = sdk::source_data(api, None);
    let data = binding("patch", media).to_string();
    sdk::document(kind, Some(&source), Some(&data))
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

/// Whether `document`'s binding still names `media` once a refresh applies `row`.
fn keeps(row: &Value, document: &ConformantDocument, media: &str) -> bool {
    applied(row, &held(document))["media"] == media
}

/// Without media a body goes under the decided type. Each declared type named in `media`
/// goes under that type as named. An omitted optional body goes without one.
async fn decided_bodies(kind: &str, version: &str) {
    for (declared, chosen) in decided_sets() {
        for required in [true, false] {
            let case = format!("{version} {declared:?} required={required}");
            let api = description(version, "patch", &declared, required);
            let unchosen = binding("patch", None);
            let (text, body) = payload(chosen);
            call(kind, &api, &unchosen, &input(text)).await.sent(
                &case,
                "patch",
                Some(chosen),
                Some(body),
            );
            for &media in &declared {
                let (text, body) = payload(media);
                call(kind, &api, &binding("patch", Some(media)), &input(text))
                    .await
                    .sent(&case, "patch", Some(media), Some(body));
            }
            if !required {
                call(kind, &api, &unchosen, "{}")
                    .await
                    .sent(&case, "patch", None, None);
            }
        }
    }
}

/// Without media a supplied body is refused before any request, in either order. A
/// required body is refused as unchosen. An omitted optional body goes without a type.
async fn open_choices_wait(kind: &str, version: &str) {
    for declared in open_sets() {
        for required in [true, false] {
            let case = format!("{version} {declared:?} required={required}");
            let api = description(version, "patch", &declared, required);
            let unchosen = binding("patch", None);
            let (text, _) = payload(declared[0]);
            let refused = call(kind, &api, &unchosen, &input(text)).await;
            let code = refused.refused(&case);
            let lacking = profile_may_lack(version, &declared);
            if required {
                let lacked = lacking && code == UNIMPLEMENTED;
                assert!(code == UNCHOSEN || lacked, "{case}: {code}");
                continue;
            }
            let omitted = call(kind, &api, &unchosen, "{}").await;
            if lacking && !omitted.completed {
                omitted.refused(&case);
                continue;
            }
            omitted.sent(&case, "patch", None, None);
        }
    }
}

/// Each declared type, or a concrete type inside a sole range, named in `media` settles the
/// choice and goes as written, in either order. An omitted optional body still goes without
/// a type.
async fn explicit_media(kind: &str, version: &str) {
    for declared in open_sets() {
        let ranged = declared.iter().all(|media| media.contains('*'));
        let mut named = if ranged {
            vec![MERGE, JSON_PATCH]
        } else {
            declared.clone()
        };
        if declared.contains(&MERGE) {
            named.push(MERGE_SPELLED);
        }
        for required in [true, false] {
            let api = description(version, "patch", &declared, required);
            for &media in &named {
                let case = format!("{version} {declared:?} required={required} {media}");
                let chosen = binding("patch", Some(media));
                let (text, body) = payload(media);
                let sent = call(kind, &api, &chosen, &input(text)).await;
                if profile_may_lack(version, &declared) && !sent.completed {
                    sent.refused(&case);
                    continue;
                }
                sent.sent(&case, "patch", Some(media), Some(body));
                if !required {
                    call(kind, &api, &chosen, "{}")
                        .await
                        .sent(&case, "patch", None, None);
                }
            }
        }
    }
}

/// A `media` the operation does not declare, a range, or a malformed one refuses a supplied
/// body before any request. A sole remaining type never stands in for it. An omitted
/// optional body needs no media, so a well-formed undeclared type leaves the call bodiless.
async fn invalid_media(kind: &str, version: &str) {
    let invalid = [
        STRATEGIC,
        "application/xml",
        MERGE,
        "*/*",
        "application/*",
        "json",
    ];
    for declared in [
        vec![JSON_PATCH, MERGE],
        vec![MERGE, JSON_PATCH],
        vec![JSON_PATCH],
    ] {
        for required in [true, false] {
            let api = description(version, "patch", &declared, required);
            for media in invalid {
                if declared.contains(&media) {
                    continue;
                }
                let case = format!("{version} {declared:?} required={required} {media}");
                let chosen = binding("patch", Some(media));
                call(kind, &api, &chosen, &input(MERGE_DOC))
                    .await
                    .refused(&case);
                let concrete = media.contains('/') && !media.contains('*');
                if !required && concrete {
                    call(kind, &api, &chosen, "{}")
                        .await
                        .sent(&case, "patch", None, None);
                }
            }
        }
    }
}

/// Check a required PATCH body under `api`. Without media it is sent under `chosen`, or
/// refused as unchosen before any request when nothing is chosen. An explicit `MERGE` is
/// sent as written either way.
async fn decides(case: &str, kind: &str, api: &Value, chosen: Option<&str>) {
    let unchosen = call(kind, api, &binding("patch", None), &input(MERGE_DOC)).await;
    match chosen {
        Some(media) => unchosen.sent(case, "patch", Some(media), Some(MERGE_DOC)),
        None => assert_eq!(unchosen.refused(case), UNCHOSEN, "{case}"),
    }
    call(kind, api, &binding("patch", Some(MERGE)), &input(MERGE_DOC))
        .await
        .sent(case, "patch", Some(MERGE), Some(MERGE_DOC));
}

/// Declarations decide where they apply. A Swagger operation's own `consumes` replaces the
/// document's, and a 3.x request body reached through a reference decides as an inline one.
async fn placed_declarations(kind: &str, version: &str) {
    if version == "2.0" {
        for (top, own, chosen) in [
            (vec![JSON_PATCH, MERGE], None, None),
            (vec![JSON_PATCH, MERGE], Some(vec![MERGE]), Some(MERGE)),
            (vec![MERGE], Some(vec![JSON_PATCH, MERGE]), None),
            (vec![MERGE], None, Some(MERGE)),
        ] {
            let case = format!("{version} consumes {top:?} operation {own:?}");
            let mut api = description(version, "patch", &[], true);
            api["consumes"] = json!(top);
            let operation = api["paths"]["/items"]["patch"].as_object_mut().unwrap();
            match own {
                Some(own) => operation.insert("consumes".into(), json!(own)),
                None => operation.remove("consumes"),
            };
            decides(&case, kind, &api, chosen).await;
        }
        return;
    }
    for (declared, chosen) in [
        (vec![JSON_PATCH, MERGE], None),
        (vec![MERGE, JSON_PATCH], None),
        (vec![MERGE], Some(MERGE)),
    ] {
        let case = format!("{version} referenced {declared:?}");
        let mut api = description(version, "patch", &declared, true);
        let operation = &mut api["paths"]["/items"]["patch"];
        let body = operation["requestBody"].clone();
        operation["requestBody"] = json!({"$ref": "#/components/requestBodies/Edit"});
        api["components"] = json!({"requestBodies": {"Edit": body}});
        decides(&case, kind, &api, chosen).await;
    }
}

/// Discovery reports every target. Projection writes no guessed type. An open choice is
/// omitted with the media it waits for. An optional body may also be offered without a type
/// or a body slot, and realization sends that binding bodiless. A decided type may be left
/// to realization, which sends the body under it.
async fn projection(kind: &str, version: &str) {
    for declared in open_sets() {
        for required in [true, false] {
            let case = format!("{version} {declared:?} required={required}");
            let api = description(version, "patch", &declared, required);
            let pulled = pull(kind, &api).await;
            assert_eq!(pulled.targets(), 1, "{case}");
            let result = sdk::result_json(&pulled.result);
            let Some(key) = sdk::binding_for(&pulled.result, "/items", "patch") else {
                let omitted = result["report"]["omitted"].as_array().unwrap();
                let entry = omitted.iter().find(|e| e["details"]["target"] == POINTER);
                let entry = entry.expect("the operation is reported");
                if !profile_may_lack(version, &declared) {
                    assert_eq!(entry["reasonCode"], UNCHOSEN_REASON, "{case}: {entry}");
                    let note = entry.to_string();
                    assert!(note.contains("/media"), "{case}: {note}");
                    for media in declared.iter().filter(|media| !media.contains('*')) {
                        assert!(note.contains(media), "{case}: {note}");
                    }
                }
                continue;
            };
            assert!(!required, "{case}: {}", result["additions"]);
            let data = &result["additions"]["bindings"][key.as_str()]["data"];
            assert!(data.get("media").is_none(), "{case}: {data}");
            assert!(data["input"].get("body").is_none(), "{case}: {data}");
            let request = BindingRequest::new(pulled.document.clone(), key);
            call_request(request, "{}")
                .await
                .sent(&case, "patch", None, None);
        }
    }
    for (declared, chosen) in decided_sets() {
        let case = format!("{version} {declared:?}");
        let api = description(version, "patch", &declared, true);
        let pulled = pull(kind, &api).await;
        let Some(key) = sdk::binding_for(&pulled.result, "/items", "patch") else {
            panic!("{case}: no binding is offered");
        };
        let result = sdk::result_json(&pulled.result);
        let data = &result["additions"]["bindings"][key.as_str()]["data"];
        if let Some(media) = data.get("media") {
            assert_eq!(media.as_str(), Some(chosen), "{case}: {data}");
        }
        assert_eq!(data["input"]["body"], "payload", "{case}: {data}");
        let (text, body) = payload(chosen);
        let request = BindingRequest::new(pulled.document.clone(), key);
        call_request(request, &input(text))
            .await
            .sent(&case, "patch", Some(chosen), Some(body));
    }
}

/// A refresh keeps a declared election and sends it. It leaves an open choice to the author
/// and proposes no type. It reports a withdrawn election, keeps it, and refuses a supplied
/// body under it. An explicit alias is kept beside the preferred type.
async fn refresh_held(kind: &str, version: &str) {
    for required in [true, false] {
        for declared in [vec![JSON_PATCH, MERGE], vec![MERGE, JSON_PATCH]] {
            let case = format!("{version} {declared:?} required={required}");
            let api = description(version, "patch", &declared, required);
            let elected = authored(kind, &api, Some(MERGE));
            let (checked, after) = repull(elected.clone()).await;
            let row = existing(&checked);
            assert_ne!(row["reasonCode"], UNCHOSEN_REASON, "{case}: {row}");
            assert_ne!(row["reasonCode"], UNMATCHED_REASON, "{case}: {row}");
            assert!(keeps(row, &elected, MERGE), "{case}: {row}");
            assert_eq!(held(&after.document)["media"], MERGE, "{case}");
            let request = BindingRequest::new(elected, sdk::BINDING);
            call_request(request, &input(MERGE_DOC)).await.sent(
                &case,
                "patch",
                Some(MERGE),
                Some(MERGE_DOC),
            );

            let open = authored(kind, &api, None);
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
        for declared in [
            vec![JSON_PATCH, STRATEGIC],
            vec![STRATEGIC, JSON_PATCH],
            vec![JSON_PATCH],
        ] {
            let case = format!("{version} withdrawn {declared:?} required={required}");
            let api = description(version, "patch", &declared, required);
            let elected = authored(kind, &api, Some(MERGE));
            let (checked, after) = repull(elected.clone()).await;
            let row = existing(&checked);
            assert_ne!(row["status"], "current", "{case}: {row}");
            assert_eq!(row["reasonCode"], UNMATCHED_REASON, "{case}: {row}");
            assert!(row.to_string().contains("/media"), "{case}: {row}");
            assert!(keeps(row, &elected, MERGE), "{case}: {row}");
            assert_eq!(held(&after.document)["media"], MERGE, "{case}");
            let request = || BindingRequest::new(elected.clone(), sdk::BINDING);
            call_request(request(), &input(MERGE_DOC))
                .await
                .refused(&case);
            if !required {
                call_request(request(), "{}")
                    .await
                    .sent(&case, "patch", None, None);
            }
        }
        for declared in [vec![JSON, TEXT_JSON], vec![TEXT_JSON, JSON]] {
            let case = format!("{version} alias {declared:?} required={required}");
            let api = description(version, "patch", &declared, required);
            let elected = authored(kind, &api, Some(TEXT_JSON));
            let (checked, after) = repull(elected.clone()).await;
            let row = existing(&checked);
            assert_ne!(row["reasonCode"], UNCHOSEN_REASON, "{case}: {row}");
            assert_ne!(row["reasonCode"], UNMATCHED_REASON, "{case}: {row}");
            assert!(keeps(row, &elected, TEXT_JSON), "{case}: {row}");
            assert_eq!(held(&after.document)["media"], TEXT_JSON, "{case}");
            let request = BindingRequest::new(elected, sdk::BINDING);
            call_request(request, &input(MERGE_DOC)).await.sent(
                &case,
                "patch",
                Some(TEXT_JSON),
                Some(MERGE_DOC),
            );
        }
    }
}

/// POST and PUT keep the rules the kinds already pin. In 3.x a sole range goes as
/// `application/json`, the one JSON type beside text is chosen, two JSON types wait for
/// `media`, and a pull writes one declared type for two JSON keys. Swagger 2.0 sends a sole
/// JSON type and refuses a sole `application/*` PUT as a profile it does not implement.
async fn other_methods(kind: &str, version: &str) {
    if version == "2.0" {
        let api = description(version, "post", &[JSON], true);
        call(kind, &api, &binding("post", None), &input(MERGE_DOC))
            .await
            .sent("2.0 post", "post", Some(JSON), Some(MERGE_DOC));
        let api = description(version, "put", &["application/*"], true);
        for media in [None, Some(MERGE)] {
            let case = format!("{version} put {media:?}");
            let result = call(kind, &api, &binding("put", media), &input(MERGE_DOC)).await;
            assert_eq!(result.refused(&case), UNIMPLEMENTED, "{case}");
        }
        return;
    }
    for method in ["post", "put"] {
        for (declared, chosen) in [
            (vec!["*/*"], Some(JSON)),
            (vec!["application/*"], Some(JSON)),
            (vec![JSON_PATCH], Some(JSON_PATCH)),
            (
                vec!["application/vnd.notes+json", TEXT],
                Some("application/vnd.notes+json"),
            ),
            // A patch document type beside another leaves open what the body does.
            (vec![JSON_PATCH, TEXT], None),
            (vec![TEXT, JSON_PATCH], None),
            (vec![JSON_PATCH, MERGE], None),
        ] {
            let case = format!("{version} {method} {declared:?}");
            let api = description(version, method, &declared, true);
            let unchosen = binding(method, None);
            let result = call(kind, &api, &unchosen, &input(MERGE_DOC)).await;
            match chosen {
                Some(media) => result.sent(&case, method, Some(media), Some(MERGE_DOC)),
                None => {
                    result.refused(&case);
                }
            }
        }
        let declared = [JSON_PATCH, MERGE];
        let case = format!("{version} {method} pull");
        let pulled = pull(kind, &description(version, method, &declared, true)).await;
        assert!(sdk::binding_for(&pulled.result, "/items", method).is_none());
        let result = sdk::result_json(&pulled.result);
        let omitted = &result["report"]["omitted"][0];
        assert_eq!(omitted["reasonCode"], UNCHOSEN_REASON, "{case}: {omitted}");
        for media in declared {
            let api = description(version, method, &declared, true);
            let (text, body) = payload(media);
            call(kind, &api, &binding(method, Some(media)), &input(text))
                .await
                .sent(&case, method, Some(media), Some(body));
        }
    }
}

/// POST and PUT under PD-7. An implicit JSON representation must not replace an
/// explicit choice, or survive an edit which leaves JSON versus text open.
async fn wildcard_refresh(kind: &str, version: &str) {
    const VENDOR: &str = "application/vnd.notes+json";
    for required in [false, true] {
        let authored = |api: &Value, media| {
            sdk::document(
                kind,
                Some(&sdk::source_data(api, None)),
                Some(&binding("put", media).to_string()),
            )
        };
        let case = format!("{version} PUT required={required}");
        let mut api = description(version, "put", &["*/*"], required);
        let set_schema = |api: &mut Value, schema: Value| {
            let put = &mut api["paths"]["/items"]["put"];
            if kind == KIND_20 {
                put["parameters"][0]["schema"] = schema;
            } else {
                put["requestBody"]["content"]["*/*"]["schema"] = schema;
            }
        };
        set_schema(&mut api, json!({"type":"string"}));
        let pulled = pull(kind, &api).await;
        assert_eq!(pulled.targets(), 1);
        let fresh = sdk::result_json(&pulled.result);
        if required {
            let omitted = &fresh["report"]["omitted"][0];
            assert_eq!(omitted["reasonCode"], UNCHOSEN_REASON, "{case}: {omitted}");
            assert!(omitted.to_string().contains("/media"));
        } else {
            let added = &fresh["report"]["added"][0];
            let data = &fresh["additions"]["bindings"][added["binding"].as_str().unwrap()]["data"];
            assert!(data["input"].get("body").is_none(), "{case}: {data}");
            assert!(added.to_string().contains("/media"), "{case}: {added}");
        }
        let (check, _) = repull(authored(&api, None)).await;
        let open = existing(&check);
        assert_eq!(open["reasonCode"], UNCHOSEN_REASON, "{case}: {open}");
        assert!(open.get("proposal").is_none(), "{case}: {open}");

        let explicit = authored(&api, Some(VENDOR));
        let (check, _) = repull(explicit.clone()).await;
        let row = existing(&check);
        assert_ne!(row["reasonCode"], UNCHOSEN_REASON, "{case}: {row}");
        assert!(keeps(row, &explicit, VENDOR), "{case}: {row}");
        assert!(!row.to_string().contains("wildcard-request-json"));
        call(kind, &api, &binding("put", Some(VENDOR)), &input(r#""x""#))
            .await
            .sent(&case, "put", Some(VENDOR), Some(r#""x""#));

        let withdrawn = description(version, "put", &[JSON], required);
        // A now-redundant but still valid election remains the author's to keep.
        let selected = "Application/JSON";
        let equivalent = authored(&withdrawn, Some(selected));
        let (check, _) = repull(equivalent.clone()).await;
        let row = existing(&check);
        assert_ne!(row["reasonCode"], UNMATCHED_REASON, "{case}: {row}");
        assert!(keeps(row, &equivalent, selected), "{case}: {row}");

        let (check, _) = repull(authored(&withdrawn, Some(VENDOR))).await;
        let row = existing(&check);
        assert_eq!(row["reasonCode"], UNMATCHED_REASON, "{case}: {row}");
        assert!(row.get("proposal").is_none(), "{case}: {row}");
        let bound = binding("put", Some(VENDOR));
        call(kind, &withdrawn, &bound, &input(MERGE_DOC))
            .await
            .refused(&case);
        if !required {
            call(kind, &withdrawn, &bound, "{}")
                .await
                .sent(&case, "put", None, None);
        }

        set_schema(&mut api, json!({"$ref":"#/missing"}));
        let (check, _) = repull(authored(&api, None)).await;
        let row = existing(&check);
        assert_eq!(row["reasonCode"], UNCHOSEN_REASON, "{case}: {row}");
        assert!(
            row.to_string().contains("could not be resolved"),
            "{case}: {row}"
        );
        let bound = binding("put", None);
        call(kind, &api, &bound, &input(MERGE_DOC))
            .await
            .refused(&case);
        if !required {
            call(kind, &api, &bound, "{}")
                .await
                .sent(&case, "put", None, None);
        }
    }
}

/// One test per check and kind.
macro_rules! kinds {
    ($($module:ident: $kind:expr, $version:literal;)*) => {$(
        mod $module {
            use super::*;

            #[tokio::test]
            async fn a_body_goes_under_the_one_type_the_declarations_decide() {
                decided_bodies($kind, $version).await;
            }

            #[tokio::test]
            async fn an_open_choice_waits_for_media_and_sends_nothing() {
                open_choices_wait($kind, $version).await;
            }

            #[tokio::test]
            async fn an_explicit_media_settles_an_open_choice_as_written() {
                explicit_media($kind, $version).await;
            }

            #[tokio::test]
            async fn an_invalid_media_is_refused_before_any_request() {
                invalid_media($kind, $version).await;
            }

            #[tokio::test]
            async fn inherited_and_referenced_declarations_decide_in_place() {
                placed_declarations($kind, $version).await;
            }

            #[tokio::test]
            async fn a_pull_explains_an_open_choice_and_offers_a_decided_one() {
                projection($kind, $version).await;
            }

            #[tokio::test]
            async fn refresh_keeps_an_explicit_media_and_reports_a_withdrawn_one() {
                refresh_held($kind, $version).await;
            }

            #[tokio::test]
            async fn a_wildcard_put_respects_authority_on_refresh() {
                wildcard_refresh($kind, $version).await;
            }

            #[tokio::test]
            async fn other_methods_keep_their_media_rules() {
                other_methods($kind, $version).await;
            }
        }
    )*};
}

kinds! {
    swagger_20: KIND_20, "2.0";
    openapi_30: KIND_30, "3.0.4";
    openapi_31: KIND_31, "3.1.2";
    openapi_32: KIND_32, "3.2.0";
}

#[test]
fn a_prepared_source_exposes_the_implicit_request_media_of_each_snapshot() {
    use openbindings_invocation::CancellationToken;
    use openbindings_openapi::RequestMediaElection::{Format, Open};
    for (kind, version) in [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.0"),
    ] {
        let provider = OpenApi::default();
        let snapshot = |api: &Value, method: &str, media: Option<&str>| {
            let document = sdk::document(
                kind,
                Some(&sdk::source_data(api, None)),
                Some(&binding(method, media).to_string()),
            );
            let prepared = provider.prepare_source(
                document.source(sdk::SOURCE).unwrap(),
                &CancellationToken::new(),
            );
            assert_eq!(prepared.implicit_request_media("missing"), None);
            let result = prepared.implicit_request_media(sdk::BINDING);
            let legacy = if method == "patch" {
                result.as_ref()
            } else {
                None
            };
            assert_eq!(
                prepared.patch_media_open(sdk::BINDING),
                legacy == Some(&Open)
            );
            assert_eq!(
                prepared.elected_patch_media(sdk::BINDING).as_ref(),
                match legacy {
                    Some(Format(media)) => Some(media),
                    _ => None,
                }
            );
            result
        };
        for method in ["post", "put", "delete"] {
            // A 3.0 DELETE has no body the kind sends.
            if (kind, method) == (KIND_30, "delete") {
                continue;
            }
            let mut api = description(version, method, &["*/*"], false);
            assert_eq!(snapshot(&api, method, None), Some(Format(JSON.into())));
            assert_eq!(snapshot(&api, method, Some(JSON)), None);
            let operation = &mut api["paths"]["/items"][method];
            if kind == KIND_20 {
                operation["parameters"][0]["schema"] = json!({"type":"string"});
            } else {
                operation["requestBody"]["content"]["*/*"]["schema"] = json!({"type":"string"});
            }
            // Only Swagger 2.0 holds a string back under every method.
            let held = kind == KIND_20 || method != "delete";
            let expected = if held { Open } else { Format(JSON.into()) };
            assert_eq!(snapshot(&api, method, None), Some(expected));
            assert_eq!(snapshot(&api, method, Some(JSON)), None);
            let replacement = description(version, method, &["Application/Vnd.Acme+Json"], true);
            assert_eq!(
                snapshot(&replacement, method, None),
                Some(Format("application/vnd.acme+json".into()))
            );
            let mut empty = replacement;
            empty["paths"]["/items"][method] = json!({"responses":{"204":{"description":"empty"}}});
            assert_eq!(snapshot(&empty, method, None), None);
        }
        let patch = description(version, "patch", &["*/*"], false);
        assert_eq!(snapshot(&patch, "patch", None), Some(Open));
        assert_eq!(snapshot(&patch, "patch", Some(MERGE)), None);
        let elected = description(version, "patch", &[MERGE_SPELLED], true);
        assert_eq!(
            snapshot(&elected, "patch", None),
            Some(Format(MERGE.into()))
        );
        let delete = description(version, "delete", &[JSON], true);
        let sent = (kind != KIND_30).then(|| Format(JSON.into()));
        assert_eq!(snapshot(&delete, "delete", None), sent);
        if kind == KIND_20 {
            // This edition's non-PATCH preview has no usable profile for this range.
            let unavailable = description(version, "put", &["application/*"], true);
            assert_eq!(snapshot(&unavailable, "put", None), None);
        }
    }
}

/// A QUERY body and one under `additionalOperations` follow the PATCH rule (OA32-021), so a
/// refresh can tell when their format came open too.
#[test]
fn a_query_or_additional_method_exposes_its_implicit_request_media() {
    use openbindings_invocation::CancellationToken;
    use openbindings_openapi::RequestMediaElection::{Format, Open};
    let provider = OpenApi::default();
    let snapshot = |additional: bool, media: &[&str], chosen: Option<&str>| {
        let mut api = description("3.2.0", "query", media, false);
        let mut data = binding("query", chosen);
        if additional {
            let item = &mut api["paths"]["/items"];
            *item = json!({"additionalOperations": {"PURGE": item["query"].take()}});
            data.as_object_mut().unwrap().remove("method");
            data["additionalMethod"] = json!("PURGE");
        }
        let document = sdk::document(
            KIND_32,
            Some(&sdk::source_data(&api, None)),
            Some(&data.to_string()),
        );
        let source = document.source(sdk::SOURCE).unwrap();
        let prepared = provider.prepare_source(source, &CancellationToken::new());
        assert!(!prepared.patch_media_open(sdk::BINDING));
        assert_eq!(prepared.elected_patch_media(sdk::BINDING), None);
        prepared.implicit_request_media(sdk::BINDING)
    };
    for additional in [false, true] {
        assert_eq!(
            snapshot(additional, &[JSON], None),
            Some(Format(JSON.into()))
        );
        assert_eq!(snapshot(additional, &[JSON, TEXT], None), Some(Open));
        assert_eq!(snapshot(additional, &["*/*"], None), Some(Open));
        assert_eq!(snapshot(additional, &[JSON, TEXT], Some(JSON)), None);
    }
}
