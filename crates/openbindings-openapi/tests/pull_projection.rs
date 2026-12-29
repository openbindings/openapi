//! The operations a pull offers are natural and run: a closed input of the parameters'
//! own names and `payload`, a member map that places them with no evaluator, an output from
//! the success responses, and the schemas both refer to, relocated. Each pulled binding is
//! invoked through the SDK with natural input and a scripted transport, and its request
//! checked. Re-pulling judges each side of an existing binding.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::{ConformantDocument, Document, Edit, ExternalSchemas, JsonValue, ValueOutcome};
use openbindings_invocation::BindingRequest;
use openbindings_json_schema_evaluator::DefaultEvaluator;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, pin::Pin, rc::Rc, sync::Arc};

const STORAGE: &str = include_str!("fixtures/pull/storage-3.1.json");
const ISSUES: &str = include_str!("fixtures/pull/issues-3.1.json");
const REGIONAL: &str = include_str!("fixtures/pull/regional-3.1.json");
const INVENTORY: &str = include_str!("fixtures/pull/inventory-3.0.json");
const PARCELS: &str = include_str!("fixtures/parcels/parcels.json");

fn data(text: &str) -> String {
    json!({"document": text}).to_string()
}
async fn pulled(kind: &str, text: &str) -> sdk::Pulled {
    sdk::pull_new(&OpenApi::default(), kind, &data(text))
        .await
        .ok()
        .unwrap()
}
fn parse(text: &str) -> Value {
    serde_json_compat::from_str(text).unwrap()
}
/// The added operation, binding data and added schemas of a pull's result.
struct Offer {
    result: Value,
}
impl Offer {
    fn new(pulled: &sdk::Pulled) -> Self {
        Self {
            result: sdk::result_json(&pulled.result),
        }
    }
    fn operation(&self, key: &str) -> &Value {
        &self.result["additions"]["operations"][key]
    }
    fn data(&self, key: &str) -> &Value {
        &self.result["additions"]["bindings"][format!("{key}.{}", sdk::SOURCE)]["data"]
    }
    fn schema(&self, key: &str) -> &Value {
        &self.result["additions"]["schemas"][key]
    }
    fn schema_keys(&self) -> Vec<String> {
        self.result["additions"]["schemas"]
            .as_object()
            .map(|s| s.keys().cloned().collect())
            .unwrap_or_default()
    }
    /// The loss codes the added binding of `key` discloses.
    fn losses(&self, key: &str) -> Vec<String> {
        self.loss_entries(key)
            .iter()
            .map(|loss| loss["reasonCode"].as_str().unwrap().to_owned())
            .collect()
    }
    fn loss_entries(&self, key: &str) -> &[Value] {
        let binding = format!("{key}.{}", sdk::SOURCE);
        self.result["report"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["binding"] == binding)
            .unwrap()
            .get("lossy")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

/// What reached the wire for one request.
#[derive(Clone, Debug)]
struct Wire {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}
impl Wire {
    fn header(&self, name: &str) -> Option<&str> {
        let mut values = self.headers.iter().filter(|(n, _)| n == name);
        let value = values.next().map(|(_, v)| v.as_str());
        assert!(values.next().is_none(), "one {name} field at most");
        value
    }
    fn text(&self) -> Option<&str> {
        self.body
            .as_deref()
            .map(|b| std::str::from_utf8(b).unwrap())
    }
}
/// The response a scripted transport answers with.
#[derive(Clone)]
struct Reply {
    state: BodyState,
    status: u16,
    media: Option<&'static str>,
    body: &'static [u8],
}
fn reply(status: u16, media: Option<&'static str>, body: &'static str) -> Reply {
    Reply {
        state: BodyState::Complete,
        status,
        media,
        body: body.as_bytes(),
    }
}
type Seen = Rc<RefCell<Vec<Wire>>>;
fn host(
    seen: Seen,
    answer: Reply,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let (seen, answer) = (seen.clone(), answer.clone());
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        seen.borrow_mut().push(Wire {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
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
                            body: wire.body().map(|b| b.to_vec()),
                        });
                        let headers = answer
                            .media
                            .map(|m| vec![Header::new("content-type", m)])
                            .unwrap_or_default();
                        let mut response = ResponseInput::new(
                            answer.status,
                            headers,
                            Arc::from(answer.body),
                            answer.state,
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
/// Invoke the pulled binding of operation `key` with one natural input through the
/// binding invoker, which evaluates no schema, and return the request sent and the values.
async fn run(
    document: &ConformantDocument,
    key: &str,
    input: &str,
    context: Option<Value>,
    answer: Reply,
) -> (Wire, Vec<String>) {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone(), answer));
    let mut request = BindingRequest::new(document.clone(), format!("{key}.{}", sdk::SOURCE));
    if let Some(context) = context {
        request = request.with_context(sdk::context(&context));
    }
    let values = sdk::values(&provider, request, &[input]).await;
    let values = match values {
        Ok(values) => values,
        Err(error) => panic!("{key} ended with {}", error.code()),
    };
    let seen = seen.borrow();
    assert_eq!(seen.len(), 1, "{key} sends one request");
    (seen[0].clone(), values)
}
/// Whether a value satisfies the pulled operation's input or output schema. The check is
/// the test's own; the calls above make none.
fn satisfies(document: &ConformantDocument, key: &str, output: bool, value: &str) -> bool {
    let operation = document.operation(key).unwrap();
    let schema = if output {
        operation.output()
    } else {
        operation.input()
    };
    let contract = schema
        .unwrap()
        .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
        .unwrap();
    matches!(
        contract.evaluate(&JsonValue::parse(value).unwrap()),
        ValueOutcome::Satisfies
    )
}

#[tokio::test]
async fn an_azure_style_description_offers_natural_operations_with_constant_slots() {
    let pulled = pulled(KIND_31, STORAGE).await;
    assert!(pulled.complete());
    let offer = Offer::new(&pulled);
    let path = "/subscriptions/{subscriptionId}/resourceGroups/{resourceGroupName}/providers/Example.Storage/accounts/{accountName}";
    // The required `api-version` admits one value: it is a constant slot, not a member.
    let parameters = json!({
        "path": {"subscriptionId": "subscriptionId", "resourceGroupName": "resourceGroupName", "accountName": "accountName"},
        "query": {"api-version": {"const": "2024-05-01"}, "$expand": "$expand"}
    });
    let mut map = parameters.clone();
    assert_eq!(
        offer.data("StorageAccounts_GetProperties"),
        &json!({"path": path, "method": "get", "responseMedia":"application/json", "input": map})
    );
    map["query"].as_object_mut().unwrap().remove("$expand");
    map["body"] = json!("payload");
    assert_eq!(
        offer.data("StorageAccounts_Create"),
        &json!({"path": path, "method": "put", "responseMedia":"application/json", "input": map})
    );
    let get = offer.operation("StorageAccounts_GetProperties");
    assert_eq!(
        get["description"],
        "Get a storage account\n\nReturns the account's properties."
    );
    assert_eq!(get["tags"], json!(["StorageAccounts"]));
    // Members carry the parameters' own schemas, descriptions as annotations.
    assert_eq!(
        get["input"],
        json!({
            "type": "object",
            "properties": {
                "subscriptionId": {"type": "string", "format": "uuid", "description": "The subscription's identifier."},
                "resourceGroupName": {"type": "string", "minLength": 1, "maxLength": 90},
                "accountName": {"type": "string", "minLength": 3, "maxLength": 24, "pattern": "^[a-z0-9]+$", "description": "The storage account's name."},
                "$expand": {"type": "string", "enum": ["geoReplicationStats", "blobRestoreStatus"], "description": "Further properties to return."}
            },
            "required": ["subscriptionId", "resourceGroupName", "accountName"],
            "additionalProperties": false
        })
    );
    // The exact and default shapes both cover successes. The response side leaves `writeOnly`
    // properties out and the request side makes required `readOnly` properties optional, each under its own key.
    assert_eq!(
        get["output"],
        json!({"anyOf":[{"$ref":"#/schemas/StorageAccount-Output"},{"$ref":"#/schemas/ErrorResponse"}]})
    );
    let create = offer.operation("StorageAccounts_Create");
    assert_eq!(
        create["input"]["properties"]["payload"],
        json!({"$ref": "#/schemas/StorageAccount-Input"})
    );
    assert_eq!(
        create["output"],
        json!({"anyOf":[{"$ref":"#/schemas/StorageAccount-Output"},{"$ref":"#/schemas/ErrorResponse"}]})
    );
    assert_eq!(
        offer.schema_keys(),
        [
            "ErrorResponse",
            "Resource",
            "Sku",
            "StorageAccount-Input",
            "StorageAccount-Output",
            "StorageAccountProperties-Input",
            "StorageAccountProperties-Output",
            "TrackedResource"
        ]
    );
    assert_eq!(
        offer.schema("Resource")["properties"]["id"],
        json!({"type":"string","readOnly":true})
    );
    assert_eq!(
        offer.schema("StorageAccountProperties-Input")["properties"],
        json!({"provisioningState":{"type":"string","readOnly":true}, "accessTier": {"type": "string", "enum": ["Hot", "Cool"]}, "customerKey": {"type": "string", "writeOnly": true}})
    );
    assert_eq!(
        offer.schema("StorageAccountProperties-Output"),
        &json!({
            "type": "object",
            "properties": {"provisioningState": {"type": "string", "readOnly": true}, "accessTier": {"type": "string", "enum": ["Hot", "Cool"]}},
            "required": ["provisioningState"]
        })
    );
    // A schema neither side changes is relocated once.
    assert_eq!(
        offer.schema("TrackedResource")["allOf"],
        json!([{"$ref": "#/schemas/Resource"}])
    );
    let delete = offer.operation("StorageAccounts_Delete");
    assert_eq!(delete["deprecated"], true);
    assert_eq!(delete["output"], json!({"$ref":"#/schemas/ErrorResponse"}));
    assert_eq!(
        offer.losses("StorageAccounts_Create"),
        [
            "openbindings.openapi.parameter-bound-as-constant",
            "openbindings.openapi.default-success-response",
            "openbindings.openapi.response-headers-not-projected"
        ]
    );
    assert_eq!(
        offer.losses("StorageAccounts_GetProperties"),
        [
            "openbindings.openapi.parameter-bound-as-constant",
            "openbindings.openapi.default-success-response"
        ]
    );

    // Each binding runs with natural input and no evaluator.
    let document = &pulled.document;
    let context = json!({"credentials": {"https://management.storage.example.test": {"storage_auth": "fixture-token"}}});
    let input = r#"{"subscriptionId":"0b1f6471-1bf0-4dda-aec3-111122223333","resourceGroupName":"rg-1","accountName":"store7","$expand":"blobRestoreStatus"}"#;
    assert!(satisfies(
        document,
        "StorageAccounts_GetProperties",
        false,
        input
    ));
    let account = r#"{"id":"/subscriptions/0b1f6471/accounts/store7","name":"store7","type":"Example.Storage/accounts","location":"westus","sku":{"name":"Standard_LRS"},"properties":{"provisioningState":"Succeeded","accessTier":"Hot"}}"#;
    assert!(satisfies(
        document,
        "StorageAccounts_GetProperties",
        true,
        account
    ));
    let (wire, values) = run(
        document,
        "StorageAccounts_GetProperties",
        input,
        Some(context.clone()),
        reply(200, Some("application/json"), account),
    )
    .await;
    assert_eq!(wire.method, "GET");
    assert_eq!(
        wire.target,
        "https://management.storage.example.test/subscriptions/0b1f6471-1bf0-4dda-aec3-111122223333/resourceGroups/rg-1/providers/Example.Storage/accounts/store7?api-version=2024-05-01&%24expand=blobRestoreStatus"
    );
    assert_eq!(wire.header("authorization"), Some("Bearer fixture-token"));
    assert_eq!(wire.header("accept"), Some("application/json"));
    assert_eq!(values, [account]);
    // A request body leaves out what the server sets; the input schema says so.
    let create = r#"{"subscriptionId":"0b1f6471-1bf0-4dda-aec3-111122223333","resourceGroupName":"rg-1","accountName":"store7","payload":{"location":"westus","sku":{"name":"Premium_LRS"},"properties":{"accessTier":"Cool","customerKey":"k-1"}}}"#;
    assert!(satisfies(document, "StorageAccounts_Create", false, create));
    let (wire, values) = run(
        document,
        "StorageAccounts_Create",
        create,
        Some(context.clone()),
        reply(201, Some("application/json"), account),
    )
    .await;
    assert_eq!(wire.method, "PUT");
    assert!(
        wire.target
            .ends_with("/accounts/store7?api-version=2024-05-01")
    );
    assert_eq!(wire.header("content-type"), Some("application/json"));
    assert_eq!(
        wire.text(),
        Some(
            r#"{"location":"westus","sku":{"name":"Premium_LRS"},"properties":{"accessTier":"Cool","customerKey":"k-1"}}"#
        )
    );
    assert_eq!(values, [account]);
    let (wire, values) = run(
        document,
        "StorageAccounts_Delete",
        r#"{"subscriptionId":"0b1f6471-1bf0-4dda-aec3-111122223333","resourceGroupName":"rg-1","accountName":"store7"}"#,
        Some(context),
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.method, "DELETE");
    assert!(values.is_empty());
}

#[tokio::test]
async fn a_github_style_description_names_members_by_parameter_and_qualifies_a_shared_name() {
    let pulled = pulled(KIND_31, ISSUES).await;
    assert!(pulled.complete());
    let offer = Offer::new(&pulled);
    // The query `owner` shares the path parameter's name: the later location's member is
    // qualified. OpenAPI ignores an `Accept` header parameter.
    assert_eq!(
        offer.data("issues_list-for-repo")["input"],
        json!({
            "path": {"owner": "owner", "repo": "repo"},
            "query": {"milestone": "milestone", "state": "state", "labels": "labels", "since": "since", "per_page": "per_page", "page": "page", "owner": "query_owner"},
            "header": {"X-Request-Id": "X-Request-Id", "If-None-Match": "If-None-Match"}
        })
    );
    let list = offer.operation("issues_list-for-repo");
    assert_eq!(
        list["input"]["properties"]["query_owner"],
        json!({"type": "string", "description": "Issues opened by this user.", "deprecated": true})
    );
    assert_eq!(
        list["input"]["properties"]["labels"],
        json!({"type": "array", "items": {"type": "string"}})
    );
    assert_eq!(
        list["output"],
        json!({"type": "array", "items": {"$ref": "#/schemas/issue"}})
    );
    assert_eq!(
        offer.schema("issue")["properties"]["user"],
        json!({"anyOf": [{"type": "null"}, {"$ref": "#/schemas/simple-user"}]})
    );
    // A required header admitting one value is a constant slot.
    assert_eq!(
        offer.data("issues_create")["input"],
        json!({"path": {"owner": "owner", "repo": "repo"}, "header": {"X-Api-Version": {"const": "2022-11-28"}}, "query": {"body":"body", "payload":"query_payload_2", "query_payload":"query_payload"}, "body": "payload"})
    );
    let lock = offer.operation("issues_lock");
    // An optional request body is an optional member.
    assert_eq!(
        lock["input"]["required"],
        json!(["owner", "repo", "issue_number"])
    );
    assert!(lock.get("output").is_none());

    let document = &pulled.document;
    let input = r#"{"owner":"octo","repo":"hello","state":"open","labels":["bug","ui"],"per_page":50,"query_owner":"someone","X-Request-Id":"r-1"}"#;
    assert!(satisfies(document, "issues_list-for-repo", false, input));
    let issues =
        r#"[{"id":1,"number":7,"title":"Crash","state":"open","user":null,"labels":["bug"]}]"#;
    assert!(satisfies(document, "issues_list-for-repo", true, issues));
    // Anonymous is declared first, so no credential is needed.
    let (wire, values) = run(
        document,
        "issues_list-for-repo",
        input,
        None,
        reply(200, Some("application/json"), issues),
    )
    .await;
    assert_eq!(
        wire.target,
        "https://api.issues.example.test/repos/octo/hello/issues?state=open&labels=bug,ui&per_page=50&owner=someone"
    );
    assert_eq!(wire.header("x-request-id"), Some("r-1"));
    assert_eq!(wire.header("authorization"), None);
    assert_eq!(values, [issues]);
    let created =
        r#"{"id":2,"number":8,"title":"Bug","state":"open","user":{"login":"octo","id":1}}"#;
    let (wire, values) = run(
        document,
        "issues_create",
        r#"{"owner":"octo","repo":"hello","body":"query-text","query_payload_2":"page","payload":{"title":"Bug","body":"issue-text","labels":["bug"]}}"#,
        Some(json!({"credentials": {"https://api.issues.example.test": {"bearer": "fixture-token"}}})),
        reply(201, Some("application/json"), created),
    )
    .await;
    assert_eq!(wire.method, "POST");
    assert_eq!(
        wire.target,
        "https://api.issues.example.test/repos/octo/hello/issues?body=query-text&payload=page"
    );
    assert_eq!(wire.header("x-api-version"), Some("2022-11-28"));
    assert_eq!(wire.header("authorization"), Some("Bearer fixture-token"));
    assert_eq!(
        wire.text(),
        Some(r#"{"title":"Bug","body":"issue-text","labels":["bug"]}"#)
    );
    assert_eq!(values, [created]);
    let (wire, values) = run(
        document,
        "issues_lock",
        r#"{"owner":"octo","repo":"hello","issue_number":7,"payload":{"lock_reason":"resolved"}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.method, "PUT");
    assert_eq!(
        wire.target,
        "https://api.issues.example.test/repos/octo/hello/issues/7/lock"
    );
    assert!(values.is_empty());
    // Without the optional body, nothing is sent.
    let (wire, _) = run(
        document,
        "issues_lock",
        r#"{"owner":"octo","repo":"hello","issue_number":7}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.body, None);
}

#[tokio::test]
async fn servers_security_media_callbacks_and_webhooks_take_their_places() {
    let pulled = pulled(KIND_31, REGIONAL).await;
    // Webhooks are left out by the kinds' rule, so the pull is still exhaustive.
    assert!(pulled.complete());
    let offer = Offer::new(&pulled);
    let webhook = &offer.result["report"]["omitted"][0];
    assert_eq!(webhook["status"], "excluded");
    assert_eq!(webhook["rule"], "OA31-025");
    assert_eq!(webhook["details"]["target"], "/webhooks/exportFinished");
    // Two JSON media types: the first declared is written as `media`.
    assert_eq!(
        offer.data("startExport"),
        &json!({"path": "/exports", "method": "post", "responseMedia":"application/json", "media": "application/vnd.exports+json",
                "input": {"query": {"version": {"const": 3}, "dryRun": "dryRun"}, "body": "payload"}})
    );
    assert_eq!(
        offer.losses("startExport"),
        [
            "openbindings.openapi.request-media-chosen",
            "openbindings.openapi.parameter-bound-as-constant",
            "openbindings.openapi.callbacks-not-represented"
        ]
    );
    assert_eq!(offer.data("getExport")["responseMedia"], "application/json");
    assert_eq!(
        offer.operation("getExport")["output"],
        json!({"$ref": "#/schemas/Export"})
    );
    assert_eq!(
        offer.losses("getExport"),
        ["openbindings.openapi.response-media-chosen"]
    );
    assert_eq!(
        offer.operation("downloadExport")["output"],
        json!({"type": "string", "contentEncoding": "base64"})
    );
    // A response to HEAD carries no content.
    assert!(offer.operation("checkExport").get("output").is_none());
    // `default` gives the output when no success response is declared.
    assert_eq!(
        offer.operation("putNote"),
        &json!({"input": {"type": "object", "properties": {"payload": {"type": "string"}}, "additionalProperties": false},
                "output": {"type": "string"}})
    );
    // A recursive schema is relocated once and refers to itself.
    assert_eq!(
        offer.schema("Filter")["properties"]["and"],
        json!({"type": "array", "items": {"$ref": "#/schemas/Filter"}})
    );

    let document = &pulled.document;
    // The document offers two logins, so each context elects the one it holds.
    let regional = |region: &str, credentials: Value| {
        json!({
            "security": credentials.as_object().unwrap().keys().collect::<Vec<_>>(),
            "server": {"url": "https://{region}.exports.example.test/{basePath}", "variables": {"region": region}},
            "credentials": {format!("https://{region}.exports.example.test"): credentials}
        })
    };
    let export = r#"{"id":"e-1","status":"running"}"#;
    let input = r#"{"dryRun":true,"payload":{"format":"csv","filter":{"and":[{"since":"2026-01-01T00:00:00Z"}]}}}"#;
    assert!(satisfies(document, "startExport", false, input));
    let (wire, values) = run(
        document,
        "startExport",
        input,
        Some(regional("us", json!({"api_key": "fixture-key"}))),
        reply(202, Some("application/json"), export),
    )
    .await;
    assert_eq!(
        wire.target,
        "https://us.exports.example.test/v3/exports?version=3&dryRun=true"
    );
    assert_eq!(
        wire.header("content-type"),
        Some("application/vnd.exports+json")
    );
    assert_eq!(wire.header("x-api-key"), Some("fixture-key"));
    assert_eq!(
        wire.text(),
        Some(r#"{"format":"csv","filter":{"and":[{"since":"2026-01-01T00:00:00Z"}]}}"#)
    );
    assert_eq!(values, [export]);
    let global = json!({
        "server": {"url": "https://exports.example.test/v3"},
        "security": ["bearer"],
        "credentials": {"https://exports.example.test": {"bearer": "fixture-token"}}
    });
    let (wire, values) = run(
        document,
        "getExport",
        r#"{"exportId":"e-1","session":"s-9"}"#,
        Some(global.clone()),
        reply(200, Some("application/json"), export),
    )
    .await;
    assert_eq!(wire.target, "https://exports.example.test/v3/exports/e-1");
    assert_eq!(wire.header("cookie"), Some("session=s-9"));
    assert_eq!(wire.header("authorization"), Some("Bearer fixture-token"));
    assert_eq!(wire.header("accept"), Some("application/json"));
    assert_eq!(values, [export]);
    let (_, values) = run(
        document,
        "downloadExport",
        r#"{"exportId":"e-1"}"#,
        Some(global.clone()),
        Reply {
            state: BodyState::Complete,
            status: 200,
            media: Some("application/octet-stream"),
            body: &[0, 1, 2],
        },
    )
    .await;
    assert_eq!(values, [r#""AAEC""#]);
    let (wire, values) = run(
        document,
        "checkExport",
        r#"{"exportId":"e-1"}"#,
        Some(global.clone()),
        reply(200, Some("application/octet-stream"), ""),
    )
    .await;
    assert_eq!(wire.method, "HEAD");
    assert!(values.is_empty());
    let (wire, values) = run(
        document,
        "putNote",
        r#"{"payload":"Ship it"}"#,
        Some(global),
        reply(200, Some("text/plain"), "Ship it"),
    )
    .await;
    assert_eq!(
        wire.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(wire.text(), Some("Ship it"));
    assert_eq!(values, [r#""Ship it""#]);
}

#[tokio::test]
async fn an_openapi_30_description_is_written_as_json_schema_2020_12() {
    let pulled = pulled(KIND_30, INVENTORY).await;
    assert!(pulled.complete());
    let offer = Offer::new(&pulled);
    assert_eq!(
        offer.losses("updateItem"),
        ["openbindings.openapi.parameter-bound-as-constant"]
    );
    let update = offer.operation("updateItem");
    assert_eq!(
        update["input"]["properties"],
        json!({"sku": {"type": "string"}, "reason": {"type": ["string", "null"]}, "header_payload": {"type":"string"}, "payload": {"$ref": "#/schemas/Item-Input"}})
    );
    assert_eq!(
        offer.data("updateItem")["input"],
        json!({"path": {"sku": "sku"}, "header": {"Api-Version": {"const": "2"}, "payload":"header_payload"}, "query": {"reason": "reason"}, "body": "payload"})
    );
    // `nullable`, boolean exclusive bounds and Reference Object siblings take their 2020-12
    // forms; keywords 3.0 does not define are not written.
    let item = offer.schema("Item-Input");
    assert_eq!(
        item["properties"]["quantity"],
        json!({"type": "integer", "exclusiveMinimum": 0})
    );
    assert_eq!(
        item["properties"]["price"],
        json!({"type": "number", "maximum": 1000})
    );
    assert_eq!(
        item["properties"]["note"],
        json!({"type": ["string", "null"]})
    );
    assert_eq!(
        item["properties"]["supplier"],
        json!({"$ref": "#/schemas/Supplier"})
    );
    assert!(item["properties"].get("sku").is_none());
    assert_eq!(item["required"], json!(["quantity"]));
    assert!(
        offer.schema("Item-Output")["properties"]
            .get("secret")
            .is_none()
    );
    assert_eq!(
        offer.schema("Supplier"),
        &json!({"type": ["object", "null"], "properties": {"name": {"type": "string"}}})
    );

    let document = &pulled.document;
    let input = r#"{"sku":"A-1","reason":null,"header_payload":"revision","payload":{"quantity":2,"note":null}}"#;
    assert!(satisfies(document, "updateItem", false, input));
    let item = r#"{"sku":"A-1","quantity":2,"note":null}"#;
    let (wire, values) = run(
        document,
        "updateItem",
        input,
        None,
        reply(200, Some("application/json"), item),
    )
    .await;
    assert_eq!(wire.method, "PATCH");
    assert_eq!(wire.target, "https://inventory.example.test/api/items/A-1");
    assert_eq!(wire.header("api-version"), Some("2"));
    assert_eq!(wire.header("payload"), Some("revision"));
    assert_eq!(
        wire.header("content-type"),
        Some("application/merge-patch+json")
    );
    assert_eq!(wire.text(), Some(r#"{"quantity":2,"note":null}"#));
    assert_eq!(values, [item]);
}

#[tokio::test]
async fn every_pulled_parcels_binding_runs_with_natural_input() {
    let pulled = pulled(KIND_31, PARCELS).await;
    assert!(pulled.lossless());
    let document = &pulled.document;
    let (wire, values) = run(
        document,
        "get_parcels_parcelId",
        r#"{"parcelId":"box 7","query_parcelId":"alias-9"}"#,
        None,
        reply(
            200,
            Some("application/json"),
            r#"{"tracking":9007199254740993}"#,
        ),
    )
    .await;
    assert_eq!(
        wire.target,
        "https://parcel.example.invalid/api/parcels/box%207?parcelId=alias-9"
    );
    assert_eq!(values, [r#"{"tracking":9007199254740993}"#]);
    let (wire, values) = run(
        document,
        "createParcel",
        r#"{"payload":{"tracking":9007199254740993}}"#,
        None,
        reply(201, Some("application/json"), "null"),
    )
    .await;
    assert_eq!(wire.text(), Some(r#"{"tracking":9007199254740993}"#));
    assert_eq!(values, ["null"]);
    let (wire, values) = run(document, "health", "{}", None, reply(204, None, "")).await;
    assert_eq!(wire.target, "https://parcel.example.invalid/api/health");
    assert!(values.is_empty());
}

#[tokio::test]
async fn a_form_body_nothing_can_be_sent_under_is_omitted_when_required_and_left_out_when_optional()
{
    // A root reference cycle supplies no form schema in either kind.
    let form = |schema: Value| json!({"application/x-www-form-urlencoded": {"schema": schema}});
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let schema = json!({"$ref": "#/components/schemas/Form"});
        let description = json!({
            "openapi": version,
            "info": {"title": "Forms", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {
                "/required": {"post": {"operationId": "required",
                    "requestBody": {"required": true, "content": form(schema.clone())},
                    "responses": {"204": {"description": "empty"}}}},
                "/optional": {"post": {"operationId": "optional",
                    "parameters": [{"name": "q", "in": "query", "schema": {"type": "string"}}],
                    "requestBody": {"content": form(schema.clone())},
                    "responses": {"204": {"description": "empty"}}}}
            },
            "components": {"schemas": {"Form": schema}}
        })
        .to_string();
        let pulled = pulled(kind, &description).await;
        let omitted = sdk::omissions(&pulled.result);
        assert_eq!(
            omitted,
            [(
                "/paths/~1required/post".to_owned(),
                "implementation-unsupported".to_owned(),
                "openbindings.openapi.form-body-unimplemented".to_owned()
            )],
            "{kind}"
        );
        // The optional body is left out of the input and the binding, and disclosed.
        let operations = sdk::added_operations(&pulled.result);
        let input = &operations["optional"]["input"];
        assert_eq!(input["properties"].as_object().unwrap().len(), 1, "{kind}");
        assert!(input["properties"].get("q").is_some(), "{kind}");
        let result = sdk::result_json(&pulled.result);
        let data = &result["additions"]["bindings"]["optional.api"]["data"];
        assert_eq!(data["input"], json!({"query": {"q": "q"}}), "{kind}");
        assert!(data.get("media").is_none(), "{kind}");
        let lossy: Vec<_> = sdk::added(&pulled.result)[0]["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["reasonCode"].as_str().unwrap().to_owned())
            .collect();
        assert!(
            lossy.contains(&"openbindings.openapi.request-body-not-sendable".to_owned()),
            "{kind}: {lossy:?}"
        );
    }
}

#[tokio::test]
async fn a_pull_passes_over_a_form_nothing_can_be_sent_under_for_another_key() {
    // Neither declared key is chosen without `media`, so a pull writes the first concrete
    // key a body can be sent under: the form, whose root reference cycles, carries no
    // body here, so the text key is written, and the binding it proposes is called.
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let schema = json!({"$ref": "#/components/schemas/Form"});
        let description = json!({
            "openapi": version,
            "info": {"title": "Forms", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/notes": {"post": {"operationId": "note",
                "requestBody": {"required": true, "content": {
                    "application/x-www-form-urlencoded": {"schema": schema},
                    "text/plain": {}
                }},
                "responses": {"204": {"description": "empty"}}}}},
            "components": {"schemas": {"Form": schema}}
        })
        .to_string();
        let pulled = pulled(kind, &description).await;
        assert!(sdk::omissions(&pulled.result).is_empty(), "{kind}");
        let result = sdk::result_json(&pulled.result);
        let data = &result["additions"]["bindings"]["note.api"]["data"];
        assert_eq!(data["media"], "text/plain", "{kind}");
        assert_eq!(data["input"], json!({"body": "payload"}), "{kind}");
        let operations = sdk::added_operations(&pulled.result);
        assert_eq!(
            operations["note"]["input"]["properties"]["payload"],
            json!({"type": "string"}),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn an_openapi_30_form_body_is_offered_and_sent_under_the_30_form_rules() {
    // OA30-014 to OA30-020: a 3.0 form schema is read under OAS 3.0.4's form rules, so a
    // pull offers its target with the form's object schema as the body, and the binding it
    // proposes sends the form.
    let description = json!({
        "openapi": "3.0.4",
        "info": {"title": "Forms", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/notes": {"post": {"operationId": "note",
            "requestBody": {"required": true, "content": {"application/x-www-form-urlencoded": {
                "schema": {"type": "object", "properties": {
                    "title": {"type": "string"},
                    "count": {"type": "integer", "nullable": true},
                    "icon": {"type": "string", "format": "byte"}
                }},
                "encoding": {"icon": {"contentType": "image/png"}}
            }}},
            "responses": {"204": {"description": "empty"}}}}}
    })
    .to_string();
    let pulled = pulled(KIND_30, &description).await;
    assert!(sdk::omissions(&pulled.result).is_empty());
    let result = sdk::result_json(&pulled.result);
    let data = &result["additions"]["bindings"]["note.api"]["data"];
    assert_eq!(data["input"], json!({"body": "payload"}));
    assert!(data.get("media").is_none());
    let (wire, _) = run(
        &pulled.document,
        "note",
        r#"{"payload":{"title":"a b","count":2,"icon":"AAE+/w=="}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.text(), Some("count=2&icon=AAE%2B%2Fw%3D%3D&title=a+b"));
}

#[tokio::test]
async fn pulled_uploads_follow_the_entry_edition_for_binary_strings() {
    for version in ["3.1.0", "3.1.1", "3.1.2"] {
        let early = version != "3.1.2";
        let post = |id: &str, media: &str| {
            json!({"post":{
                "operationId":id, "requestBody":{"required":true,"content":{media:{
                    "schema":{"$ref":"#/components/schemas/Upload"},
                    "encoding":{"caption":{"contentType":"text/plain"}}
                }}}, "responses":{"204":{"description":"uploaded"}}
            }})
        };
        let api = json!({
            "openapi":version, "info":{"title":"Uploads","version":"1"},
            "servers":[{"url":"https://example.test"}],
            "paths":{"/upload":post("upload","multipart/form-data"),
                     "/field":post("field","application/x-www-form-urlencoded")},
            "components":{"schemas":{
                "Upload":{"type":"object","required":["file"],"properties":{
                    "file":{"type":"string","format":"binary","title":"File"},
                    "alt_text":{"title":"Alt Text"},
                    "caption":{"type":"string","format":"binary"},
                    "files":{"type":"array","items":{"anyOf":[{"$ref":"#/components/schemas/File"},{"type":"null"}]}}
                }},
                "File":{"allOf":[{"type":"string"},{"format":"binary"}]}
            }}
        });
        let pulled = pulled(KIND_31, &api.to_string()).await;
        assert!(sdk::omissions(&pulled.result).is_empty());
        let offer = Offer::new(&pulled);
        for key in ["upload", "field"] {
            let body = &offer.operation(key)["input"]["properties"]["payload"];
            assert_eq!(body["required"], json!(["file"]));
            let props = &body["properties"];
            assert_eq!(props["alt_text"]["contentEncoding"], "base64");
            assert_eq!(props["file"].get("contentEncoding").is_some(), early);
            assert_eq!(
                props["files"]["items"].get("contentEncoding").is_some(),
                early
            );
            assert!(props["caption"].get("contentEncoding").is_none());
            // Invoke directly, without input schema evaluation, to exercise the writer.
            let invalid = r#"{"payload":{"file":"Zh=="}}"#;
            let seen = Seen::default();
            let provider =
                OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
            let request = BindingRequest::new(pulled.document.clone(), format!("{key}.api"));
            let result = sdk::values(&provider, request, &[invalid]).await;
            assert_eq!(result.is_err(), early, "{version} {key}");
            assert_eq!(seen.borrow().is_empty(), early);
        }
        let input = r#"{"payload":{"file":"QUI=","alt_text":"Y2F0","files":["Wg==",null],"caption":"plain"}}"#;
        let (field, _) = run(&pulled.document, "field", input, None, reply(204, None, "")).await;
        assert_eq!(
            field.text(),
            Some("alt_text=Y2F0&caption=plain&file=QUI%3D&files=Wg%3D%3D")
        );
        let (upload, _) = run(
            &pulled.document,
            "upload",
            input,
            None,
            reply(204, None, ""),
        )
        .await;
        let wire = upload.text().unwrap();
        let part = |name, media, value, file| {
            format!(
                "name=\"{name}\"{}\r\nContent-Type: {media}\r\n\r\n{value}\r\n",
                if file { "; filename=\"blob\"" } else { "" }
            )
        };
        assert!(wire.contains(&part("alt_text", "application/octet-stream", "cat", true)));
        assert!(wire.contains(&part("caption", "text/plain", "plain", false)));
        let (media, file, item) = if early {
            ("application/octet-stream", "AB", "Z")
        } else {
            ("text/plain", "QUI=", "Wg==")
        };
        assert!(wire.contains(&part("file", media, file, early)));
        assert!(wire.contains(&part("files", media, item, early)));
    }
}

#[tokio::test]
async fn binary_form_notes_follow_the_media_used_for_each_member() {
    for version in ["3.1.0", "3.1.2"] {
        let post = |id: &str, media: &str, properties: Value| {
            json!({"post":{"operationId":id,"responses":{"204":{"description":"done"}},
                "requestBody":{"required":true,"content":{(media):{
                    "schema":{"type":"object","properties":properties}
                }}}
            }})
        };
        let api = json!({"openapi":version,"info":{"title":"Forms","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":{
                "/fields":post("fields","application/x-www-form-urlencoded",
                    json!({"b64":{"type":"string","format":"binary","contentEncoding":"base64"}})),
                "/parts":post("parts","multipart/form-data",json!({
                    "ce":{"type":"string","format":"binary","contentEncoding":"binary"},
                    "multi":{"type":["string","integer"],"format":"binary"}
                }))
            }
        });
        let fresh = pulled(KIND_31, &api.to_string()).await;
        let offer = Offer::new(&fresh);
        for operation in ["fields", "parts"] {
            let notes = offer.loss_entries(operation);
            assert!(
                notes
                    .iter()
                    .all(|n| n["reasonCode"] != "openbindings.openapi.form-legacy-binary-format"),
                "{version} {operation}: {notes:?}"
            );
        }
        let (fields, _) = run(
            &fresh.document,
            "fields",
            r#"{"payload":{"b64":"QUI="}}"#,
            None,
            reply(204, None, ""),
        )
        .await;
        assert_eq!(fields.text(), Some("b64=QUI%3D"));
        let (parts, _) = run(
            &fresh.document,
            "parts",
            r#"{"payload":{"ce":"QUI=","multi":"QUI="}}"#,
            None,
            reply(204, None, ""),
        )
        .await;
        let body = parts.text().unwrap();
        assert!(body.contains("name=\"ce\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\nAB\r\n"), "{body}");
        assert!(
            body.contains("name=\"multi\"\r\nContent-Type: text/plain\r\n\r\nQUI=\r\n"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_pull_offers_a_multipart_target_whose_every_member_can_be_sent() {
    // A multipart body is offered when every member its schema declares can be sent as a
    // part. A member sent as octets is projected as the Base64 string its value is, as other
    // octet content is, and so is each item of an array of them. The binding proposed sends
    // the parts. An array property declaring its own coding codes none of its items, whose
    // `items` declares none (Q299), so beside an octet `contentType` they are octet parts.
    for (kind, version, file, files, codes) in [
        (
            KIND_31,
            "3.1.2",
            json!({}),
            json!({"type": "array", "items": {"description": "Any bytes"}}),
            json!({"type": "array", "contentEncoding": "base64", "items": {"type": "string"}}),
        ),
        (
            KIND_30,
            "3.0.4",
            json!({"type": "string", "format": "binary"}),
            json!({"type": "array", "items": {"type": "string", "format": "binary"}}),
            json!({"type": "array", "format": "byte", "items": {"type": "string"}}),
        ),
    ] {
        let description = json!({
            "openapi": version,
            "info": {"title": "Uploads", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/uploads": {"post": {"operationId": "upload",
                "requestBody": {"required": true, "content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {
                        "title": {"type": "string", "description": "A caption"},
                        "meta": {"type": "object"},
                        "file": file,
                        "files": files,
                        "codes": codes,
                        "png": {"type": "string"}
                    }},
                    "encoding": {
                        "png": {"contentType": "image/png"},
                        "codes": {"contentType": "application/octet-stream"}
                    }
                }}},
                "responses": {"204": {"description": "empty"}}}}}
        })
        .to_string();
        let pulled = pulled(kind, &description).await;
        assert!(sdk::omissions(&pulled.result).is_empty(), "{kind}");
        let result = sdk::result_json(&pulled.result);
        let data = &result["additions"]["bindings"]["upload.api"]["data"];
        assert_eq!(data["input"], json!({"body": "payload"}), "{kind}");
        assert!(data.get("media").is_none(), "{kind}");
        let operations = sdk::added_operations(&pulled.result);
        let body = &operations["upload"]["input"]["properties"]["payload"]["properties"];
        let base64 = json!({"type": "string", "contentEncoding": "base64"});
        let file = if kind == KIND_31 {
            json!({"type":["string","null"],"contentEncoding":"base64"})
        } else {
            base64.clone()
        };
        assert_eq!(body["file"], file, "{kind}");
        assert_eq!(body["png"], base64, "{kind}");
        assert_eq!(
            body["files"],
            json!({"type": "array", "items": file}),
            "{kind}"
        );
        assert_eq!(
            body["codes"],
            json!({"type": "array", "items": base64}),
            "{kind}"
        );
        assert_eq!(body["title"]["type"], "string", "{kind}");
        let (wire, _) = run(
            &pulled.document,
            "upload",
            r#"{"payload":{"title":"a","file":"AAE=","files":["/w=="],"codes":["Ag=="],"png":"AQ=="}}"#,
            None,
            reply(204, None, ""),
        )
        .await;
        let boundary = wire
            .header("content-type")
            .unwrap()
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap()
            .to_owned();
        let part = |name: &str, media: &str, content: &[u8]| {
            let blob = if media == "text/plain" {
                ""
            } else {
                "; filename=\"blob\""
            };
            let mut out = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{blob}\r\nContent-Type: {media}\r\n\r\n"
            )
            .into_bytes();
            out.extend_from_slice(content);
            out.extend_from_slice(b"\r\n");
            out
        };
        let expected = [
            part("codes", "application/octet-stream", &[2]),
            part("file", "application/octet-stream", &[0, 1]),
            part("files", "application/octet-stream", &[0xff]),
            part("png", "image/png", &[1]),
            part("title", "text/plain", b"a"),
            format!("--{boundary}--\r\n").into_bytes(),
        ]
        .concat();
        assert_eq!(wire.body.as_deref(), Some(expected.as_slice()), "{kind}");
    }
}

#[tokio::test]
async fn a_discord_upload_projects_base64_and_sends_the_decoded_file() {
    let api = json!({"openapi":"3.1.0","info":{"title":"Discord upload","version":"1"},
        "servers":[{"url":"https://api.example.test"}],"paths":{"/messages":{"post":{
        "operationId":"sendMessage","responses":{"204":{"description":"sent"}},
        "requestBody":{"required":true,"content":{"multipart/form-data":{"schema":{
            "type":"object","properties":{"files[0]":{"type":"string","contentEncoding":"binary"},
            "payload_json":{"type":"string"}},"required":["files[0]"]}}}}
    }}}});
    let pulled = pulled(KIND_31, &api.to_string()).await;
    let offer = Offer::new(&pulled);
    let properties =
        &offer.operation("sendMessage")["input"]["properties"]["payload"]["properties"];
    assert_eq!(
        properties["files[0]"],
        json!({"type":"string","contentEncoding":"base64"})
    );
    let input = r#"{"payload":{"files[0]":"AP8=","payload_json":"{\"content\":\"hello\"}"}}"#;
    assert!(satisfies(&pulled.document, "sendMessage", false, input));
    let (wire, _) = run(
        &pulled.document,
        "sendMessage",
        input,
        None,
        reply(204, None, ""),
    )
    .await;
    let body = wire.body.as_deref().unwrap();
    let file = b"name=\"files[0]\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n\x00\xff\r\n";
    assert!(body.windows(file.len()).any(|w| w == file));
    let message =
        b"name=\"payload_json\"\r\nContent-Type: text/plain\r\n\r\n{\"content\":\"hello\"}\r\n";
    assert!(body.windows(message.len()).any(|w| w == message));
    assert!(
        !String::from_utf8_lossy(body)
            .to_ascii_lowercase()
            .contains("content-transfer-encoding")
    );
}

#[tokio::test]
async fn a_multipart_member_a_part_cannot_carry_keeps_its_target_from_being_offered() {
    // A member no part can carry, or one the client refuses whatever its value, is no body
    // a pull offers: a required one omits the target, and an optional one is left out.
    let properties = |member: Value| json!({"type": "object", "properties": {"title": {"type": "string"}, "m": member}});
    for (kind, version, schema) in [
        (
            KIND_31,
            "3.1.2",
            properties(json!({"type": "string", "contentEncoding": "base64"})),
        ),
        (
            KIND_30,
            "3.0.4",
            properties(json!({"type": "string", "format": "byte"})),
        ),
        // `file` is an invalid type name. The client selects no schema for a member
        // of a body schema with `patternProperties`.
        (KIND_31, "3.1.2", properties(json!({"type": "file"}))),
        (
            KIND_31,
            "3.1.2",
            json!({"type": "object", "properties": {"title": {"type": "string"}},
                "patternProperties": {"^x-": {"type": "string"}}}),
        ),
    ] {
        for required in [true, false] {
            let description = json!({
                "openapi": version,
                "info": {"title": "Uploads", "version": "1"},
                "servers": [{"url": "https://api.example.test"}],
                "paths": {"/uploads": {"post": {"operationId": "upload",
                    "requestBody": {"required": required, "content": {"multipart/form-data": {
                        "schema": schema
                    }}},
                    "responses": {"204": {"description": "empty"}}}}}
            })
            .to_string();
            let pulled = pulled(kind, &description).await;
            let omitted = sdk::omissions(&pulled.result);
            if schema["properties"]["m"].get("contentEncoding").is_some()
                || schema["properties"]["m"]["format"] == "byte"
            {
                assert_eq!(omitted, []);
                let offer = Offer::new(&pulled);
                assert_eq!(offer.data("upload")["input"], json!({"body":"payload"}));
                assert!(
                    offer
                        .losses("upload")
                        .contains(&"openbindings.openapi.part-transfer-encoding".to_owned())
                );
            } else if required {
                let (status, reason) = if schema["properties"]["m"]["type"] == "file" {
                    (
                        "excluded",
                        "openbindings.openapi.form-property-schema-unusable",
                    )
                } else {
                    (
                        "implementation-unsupported",
                        "openbindings.openapi.form-body-unimplemented",
                    )
                };
                assert_eq!(
                    omitted,
                    [(
                        "/paths/~1uploads/post".to_owned(),
                        status.to_owned(),
                        reason.to_owned()
                    )],
                    "{kind} {schema}"
                );
            } else {
                assert!(omitted.is_empty(), "{kind} {schema}");
                let result = sdk::result_json(&pulled.result);
                let data = &result["additions"]["bindings"]["upload.api"]["data"];
                assert_eq!(data["input"], json!({}), "{kind} {schema}");
            }
        }
    }
    // With another key beside it, the multipart key that cannot carry its members is
    // passed over for the next one.
    let description = |schema: Value| {
        json!({
            "openapi": "3.1.2",
            "info": {"title": "Uploads", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/uploads": {"post": {"operationId": "upload",
                "requestBody": {"required": true, "content": {
                    "multipart/form-data": {"schema": schema},
                    "text/plain": {}
                }},
                "responses": {"204": {"description": "empty"}}}}}
        })
        .to_string()
    };
    let media = |pulled: &sdk::Pulled| {
        sdk::result_json(&pulled.result)["additions"]["bindings"]["upload.api"]["data"]["media"]
            .clone()
    };
    let patterned = pulled(
        KIND_31,
        &description(json!({"type": "object", "patternProperties": {"^x-": {}}})),
    )
    .await;
    assert_eq!(media(&patterned), "text/plain");
    // A member whose value chooses its part's media type is one the client sends, so a
    // body of such members, a schema declaring none included, is offered as declared.
    let open = pulled(KIND_31, &description(json!({"type": "object"}))).await;
    assert_eq!(media(&open), "multipart/form-data");
    for (kind, version, member) in [
        (KIND_31, "3.1.2", json!({"type": ["string", "integer"]})),
        (KIND_30, "3.0.4", json!({"description": "no type"})),
    ] {
        let description = json!({
            "openapi": version,
            "info": {"title": "Uploads", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/uploads": {"post": {"operationId": "upload",
                "requestBody": {"required": true, "content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {"m": member}}
                }}},
                "responses": {"204": {"description": "empty"}}}}}
        })
        .to_string();
        let typed = pulled(kind, &description).await;
        assert!(sdk::omissions(&typed.result).is_empty(), "{kind} {member}");
        let operations = sdk::added_operations(&typed.result);
        assert_eq!(
            operations["upload"]["input"]["properties"]["payload"]["properties"]["m"], member,
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_form_urlencoded_member_sent_as_octets_is_projected_as_base64() {
    // As in multipart, a form-urlencoded member sent as the octets its Base64 value encodes
    // is projected as that Base64 string.
    let description = json!({
        "openapi": "3.1.2",
        "info": {"title": "Forms", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/forms": {"post": {"operationId": "send",
            "requestBody": {"required": true, "content": {"application/x-www-form-urlencoded": {
                "schema": {"type": "object", "properties": {"blob": {}, "name": {"type": "string"}}}
            }}},
            "responses": {"204": {"description": "empty"}}}}}
    })
    .to_string();
    let pulled = pulled(KIND_31, &description).await;
    let operations = sdk::added_operations(&pulled.result);
    let body = &operations["send"]["input"]["properties"]["payload"]["properties"];
    assert_eq!(
        body["blob"],
        json!({"type": ["string","null"], "contentEncoding": "base64"})
    );
    assert_eq!(body["name"], json!({"type": "string"}));
}

/// Each description fixture's pull: `pulled` when the SDK's checked pull admits the result
/// and the pulled document validates, or the code of the refusal it is permitted.
const FIXTURE_PULLS: &[(&str, &str)] = &[
    ("auth/parts-3.0.4.json", "pulled"),
    ("auth/parts-3.1.2.json", "pulled"),
    ("auth/service-3.0.4.json", "pulled"),
    ("auth/service-3.1.2.json", "pulled"),
    ("contrast-30.json", "pulled"),
    ("duplicate-ids.json", "pulled"),
    ("empty.json", "pulled"),
    ("future-patch.json", "pulled"),
    ("identity-31.json", "pulled"),
    ("invalid-paths.json", "pulled"),
    ("malformed-neighbor-31.json", "pulled"),
    ("malformed-only.json", "pulled"),
    ("method-conflict.json", "pulled"),
    ("minimal-31.json", "pulled"),
    ("missing-resource-31.json", "pulled"),
    ("mounted-31.json", "pulled"),
    ("originals/petstore-3.1.json", "pulled"),
    ("parcels/destinations.json", "pulled"),
    ("parcels/mounted.json", "pulled"),
    ("parcels/nested-entry.json", "pulled"),
    ("parcels/nested-parameters.json", "pulled"),
    ("parcels/nested-parts.json", "pulled"),
    ("parcels/parcels.json", "pulled"),
    ("parcels/parts.json", "pulled"),
    ("pull/inventory-3.0.json", "pulled"),
    ("pull/issues-3.1.json", "pulled"),
    ("pull/regional-3.1.json", "pulled"),
    ("pull/springdoc-3.0.json", "pulled"),
    ("pull/storage-3.1.json", "pulled"),
    ("schema-boundary-31.json", "pulled"),
    ("subordinate-defects.json", "pulled"),
    ("supplied-paths-31.json", "pulled"),
    ("unknown-path-field.json", "pulled"),
    ("v30/entry.json", "pulled"),
];

#[tokio::test]
async fn every_description_fixture_pulls_into_a_conformant_document() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut outcomes = std::collections::BTreeMap::new();
    let mut stack = vec![fixtures.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let Ok(value) = serde_json_compat::from_str::<Value>(&text) else {
                continue;
            };
            let kind = match value.get("openapi").and_then(Value::as_str) {
                Some(v) if v.starts_with("3.1.") => KIND_31,
                Some(v) if v.starts_with("3.0.") => KIND_30,
                _ => continue,
            };
            // The SDK's checked pull admits the result and validates the pulled document;
            // a description outside this implementation's reach still pulls, with gaps.
            let data = json!({"document": text, "location": "https://descriptions.example.invalid/root.json"}).to_string();
            let outcome = if sdk::pull_new(&OpenApi::default(), kind, &data)
                .await
                .is_ok()
            {
                "pulled".to_owned()
            } else {
                // Only a document the kinds' load gates or this implementation refuse.
                let document = sdk::empty(kind, &data);
                sdk::pull(&OpenApi::default(), document, sdk::SOURCE)
                    .await
                    .err()
                    .map(sdk::operational)
                    .map_or_else(|| "pulled unchecked".to_owned(), |e| e.code().to_owned())
            };
            let relative = path.strip_prefix(&fixtures).unwrap().to_string_lossy();
            outcomes.insert(relative.replace('\\', "/"), outcome);
        }
    }
    // Every fixture keeps its recorded outcome: one that pulled never starts to fail, and a
    // refusal keeps its code. A new fixture is recorded here first.
    let expected: std::collections::BTreeMap<String, String> = FIXTURE_PULLS
        .iter()
        .map(|(path, outcome)| ((*path).to_owned(), (*outcome).to_owned()))
        .collect();
    let table: String = outcomes
        .iter()
        .map(|(path, outcome)| format!("    (\"{path}\", \"{outcome}\"),\n"))
        .collect();
    assert_eq!(outcomes, expected, "actual outcomes:\n{table}");
}

/// Everything a first pull of `text` offers, adopted.
async fn adopted(kind: &str, text: &str) -> ConformantDocument {
    pulled(kind, text).await.document
}
fn edit(document: &ConformantDocument, edits: &[Edit]) -> ConformantDocument {
    Document::parse(&*document.value().text())
        .unwrap()
        .edit(edits)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant edited document")
}
fn value(v: &Value) -> JsonValue {
    JsonValue::parse(v.to_string()).unwrap()
}
/// The document with the source's description replaced.
fn described(document: &ConformantDocument, description: &Value) -> ConformantDocument {
    edit(
        document,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            value(&json!({"document": description.to_string()})),
        )],
    )
}
async fn report(document: ConformantDocument) -> (Value, sdk::Pulled) {
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    (sdk::result_json(&pulled.result), pulled)
}
/// The `existing` entry naming `name` as a binding or a schema.
fn entry<'a>(result: &'a Value, name: &str) -> &'a Value {
    result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == name || e["schema"] == name)
        .unwrap_or_else(|| panic!("no entry for {name}"))
}

#[tokio::test]
async fn a_repeated_pull_finds_its_bindings_and_schemas_current() {
    for (kind, text) in [
        (KIND_31, STORAGE),
        (KIND_31, ISSUES),
        (KIND_31, REGIONAL),
        (KIND_30, INVENTORY),
    ] {
        let document = adopted(kind, text).await;
        let (result, pulled) = report(document.clone()).await;
        assert!(pulled.complete(), "{result}");
        assert!(result["additions"].as_object().unwrap().is_empty());
        let entries = result["report"]["existing"].as_array().unwrap();
        assert!(entries.iter().all(|e| e["status"] == "current"), "{result}");
        let schemas = entries.iter().filter(|e| e.get("schema").is_some()).count();
        assert_eq!(schemas, document.schemas().map_or(0, |s| s.len()));
    }
}

#[tokio::test]
async fn a_changed_schema_is_reported_once_at_its_entry_and_a_new_operation_needing_it_conflicts() {
    let document = adopted(KIND_31, STORAGE).await;
    let mut api = parse(STORAGE);
    api["components"]["schemas"]["Sku"]["properties"]["name"]["enum"] =
        json!(["Standard_LRS", "Premium_LRS", "Standard_ZRS"]);
    api["paths"]["/skus"] = json!({"get": {
        "operationId": "Skus_List",
        "responses": {"200": {"description": "SKUs", "content": {"application/json": {
            "schema": {"type": "array", "items": {"$ref": "#/components/schemas/Sku"}}
        }}}}
    }});
    let (result, pulled) = report(described(&document, &api)).await;
    // The operations referring to `Sku` are current: the change is behind a reference
    // whose target this report accounts for, and is reported there.
    for binding in [
        "StorageAccounts_GetProperties.api",
        "StorageAccounts_Create.api",
    ] {
        assert_eq!(entry(&result, binding)["status"], "current", "{binding}");
    }
    let sku = entry(&result, "Sku");
    assert_eq!(sku["status"], "stale");
    assert_eq!(sku["change"], "breaking");
    assert!(
        sku["message"]
            .as_str()
            .unwrap()
            .contains("/properties/name/enum")
    );
    assert_eq!(
        sku["proposal"]["schema"]["properties"]["name"]["enum"],
        json!(["Standard_LRS", "Premium_LRS", "Standard_ZRS"])
    );
    // A new operation never claims the document's own `Sku`, which has another shape.
    let conflict = &result["report"]["omitted"][0];
    assert_eq!(conflict["status"], "conflict");
    assert_eq!(
        conflict["reasonCode"],
        "openbindings.openapi.schema-conflict"
    );
    assert_eq!(conflict["item"], "operations/Skus_List");
    assert_eq!(conflict["existing"], "schemas/Sku");
    assert_eq!(conflict["offered"], sku["proposal"]["schema"]);
    assert!(sdk::added(&pulled.result).is_empty());
    // Once the proposal is applied, the new operation is added and refers to it.
    let applied = edit(
        &document,
        &[Edit::set(
            &["schemas", "Sku"],
            value(&sku["proposal"]["schema"]),
        )],
    );
    let (result, pulled) = report(described(&applied, &api)).await;
    assert_eq!(entry(&result, "Sku")["status"], "current");
    assert_eq!(sdk::added(&pulled.result).len(), 1);
    assert_eq!(
        result["additions"]["operations"]["Skus_List"]["output"],
        json!({"type": "array", "items": {"$ref": "#/schemas/Sku"}})
    );
    assert!(result["additions"].get("schemas").is_none());
}

#[tokio::test]
async fn a_generated_side_is_proposed_whole_and_an_authored_one_through_its_own_map() {
    let document = adopted(KIND_31, ISSUES).await;
    let path = "/repos/{owner}/{repo}/issues";
    // The API now requires `state`, drops `milestone` and returns another output.
    let mut api = parse(ISSUES);
    let parameters = api["paths"][path]["get"]["parameters"]
        .as_array_mut()
        .unwrap();
    parameters.retain(|p| p["name"] != "milestone");
    parameters[0]["required"] = json!(true);
    api["paths"][path]["get"]["responses"]["200"]["content"]["application/json"]["schema"] =
        json!({"type": "array", "items": {"type": "string"}});
    let generated = described(&document, &api);
    let (result, _) = report(generated.clone()).await;
    let list = entry(&result, "issues_list-for-repo.api");
    assert_eq!(list["status"], "stale");
    assert_eq!(list["change"], "breaking");
    let proposal = &list["proposal"];
    assert!(
        proposal["data"]["input"]["query"]
            .get("milestone")
            .is_none()
    );
    assert_eq!(
        proposal["input"]["required"],
        json!(["owner", "repo", "state"])
    );
    assert_eq!(
        proposal["output"],
        json!({"type": "array", "items": {"type": "string"}})
    );

    // An author renamed the members. Pull keeps the map, repaired where a request now
    // needs it: no slot for `milestone`, a slot for `state`. It proposes the input that
    // map gives the target now under the author's names, beside the members of the
    // operation that the map does not take, the old names among them. The output side is
    // still pull's.
    let list_input: Value = serde_json_compat::from_str(
        &document
            .operation("issues_list-for-repo")
            .unwrap()
            .input()
            .unwrap()
            .json()
            .text(),
    )
    .unwrap();
    let renamed = |dropped: &[&str]| {
        let mut input = list_input.clone();
        let members = input["properties"].as_object_mut().unwrap();
        for (old, new) in [
            ("owner", "account"),
            ("repo", "repository"),
            ("labels", "tags"),
        ] {
            let schema = members[old].clone();
            members.insert(new.into(), schema);
        }
        for name in dropped {
            members.remove(*name).unwrap();
        }
        input["required"] = json!(["account", "repository", "owner", "repo"]);
        input
    };
    let authored = edit(
        &generated,
        &[
            Edit::set(
                &["bindings", "issues_list-for-repo.api", "data", "input"],
                value(
                    &json!({"path": {"owner": "account", "repo": "repository"}, "query": {"milestone": "milestone", "labels": "tags"}}),
                ),
            ),
            Edit::set(
                &["bindings", "issues_list-for-repo.api", "data", "x-note"],
                value(&json!("authored")),
            ),
        ],
    );
    let (result, _) = report(authored).await;
    let list = entry(&result, "issues_list-for-repo.api");
    assert_eq!(list["status"], "stale");
    assert_eq!(list["change"], "breaking");
    let mut proposal = list["proposal"].clone();
    let input = proposal.as_object_mut().unwrap().remove("input").unwrap();
    assert_eq!(
        proposal,
        json!({"data": {
            "path": path,
            "method": "get",
            "input": {"path": {"owner": "account", "repo": "repository"}, "query": {"labels": "tags", "state": "state"}},
            "x-note": "authored", "responseMedia":"application/json"
        }, "output": {"type": "array", "items": {"type": "string"}}})
    );
    assert_eq!(
        input["properties"],
        renamed(&["milestone"])["properties"],
        "{input}"
    );
    for name in ["since", "page", "per_page", "query_owner"] {
        assert!(input["properties"].get(name).is_some(), "{name}: {input}");
    }
    assert_eq!(
        input["required"],
        json!(["account", "repository", "state", "owner", "repo"])
    );
    assert_eq!(input["additionalProperties"], json!(false));

    // With nothing the wire requires, an authored map is judged through itself alone. The
    // operation's input was written for pull's map, so the input this map gives differs.
    let binding = "issues_list-for-repo.api";
    let settled = edit(
        &document,
        &[Edit::set(
            &["bindings", binding, "data", "input"],
            value(
                &json!({"path": {"owner": "account", "repo": "repository"}, "query": {"labels": "tags"}}),
            ),
        )],
    );
    let (result, _) = report(settled.clone()).await;
    let list = entry(&result, binding);
    assert_eq!(list["status"], "stale", "{result}");
    assert_eq!(list["change"], "breaking");
    assert_eq!(list["proposal"], json!({"input": renamed(&[])}));
    let members = &list["proposal"]["input"]["properties"];
    for (name, schema) in [
        (
            "account",
            json!({"type": "string", "description": "The account owner."}),
        ),
        ("repository", json!({"type": "string"})),
        (
            "tags",
            json!({"type": "array", "items": {"type": "string"}}),
        ),
    ] {
        assert_eq!(members[name], schema);
    }
    // Once the author takes that input, the binding is current, and the pull complete.
    let taken = edit(
        &settled,
        &[Edit::set(
            &["operations", "issues_list-for-repo", "input"],
            value(&list["proposal"]["input"]),
        )],
    );
    let (result, pulled) = report(taken.clone()).await;
    assert_eq!(entry(&result, binding)["status"], "current", "{result}");
    assert!(pulled.complete());
    // A change of the description is then what makes it stale.
    let mut moved = parse(ISSUES);
    moved["components"]["parameters"]["repo"]["schema"]["maxLength"] = json!(100);
    let (result, _) = report(described(&taken, &moved)).await;
    let list = entry(&result, binding);
    assert_eq!(list["status"], "stale", "{result}");
    assert_eq!(
        list["proposal"]["input"]["properties"]["repository"],
        json!({"type": "string", "maxLength": 100})
    );
}

#[tokio::test]
async fn a_constant_pull_would_not_write_is_kept_as_the_authors() {
    // The binding restricts every call to one tenant with a constant slot. The target's
    // `tenant` parameter is optional, so pull would write a member for it, never this
    // constant: the slot is an author's, which pull keeps.
    let api = json!({
        "openapi": "3.1.2",
        "info": {"title": "Items", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/items": {"get": {
            "parameters": [
                {"name": "q", "in": "query", "schema": {"type": "string"}},
                {"name": "tenant", "in": "query", "schema": {"type": "string"}}
            ],
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    let document = sdk::conformant(
        &json!({
            "openbindings": "0.2.0",
            "operations": {"list": {"input": {
                "type": "object",
                "properties": {"q": {"type": "string"}},
                "additionalProperties": false
            }}},
            "sources": {"api": {"kind": KIND_31, "data": {"document": api.to_string()}}},
            "bindings": {"list.api": {"operation": "list", "source": "api", "data": {
                "path": "/items", "method": "get",
                "input": {"query": {"q": "q", "tenant": {"const": "staging"}}}
            }}}
        })
        .to_string(),
    );
    let (result, _) = report(document.clone()).await;
    // The constant gives the operation no member, so the map gives it the input it has.
    assert_eq!(entry(&result, "list.api")["status"], "current", "{result}");
    // When the description moves, pull proposes the input the map now gives, and keeps the
    // constant: the binding's data is not proposed.
    let mut moved = api.clone();
    moved["paths"]["/items"]["get"]["parameters"][0]["schema"]["maxLength"] = json!(64);
    let (result, _) = report(described(&document, &moved)).await;
    let list = entry(&result, "list.api");
    assert_eq!(list["status"], "stale", "{result}");
    assert_eq!(list["change"], "breaking");
    assert_eq!(
        list["proposal"],
        json!({"input": {"type": "object", "properties": {"q": {"type": "string", "maxLength": 64}},
            "additionalProperties": false}})
    );
}

#[tokio::test]
async fn an_authored_map_gives_each_member_the_schemas_of_its_slots() {
    let api = json!({
        "openapi": "3.1.2",
        "info": {"title": "Items", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {
            "/items/{id}": {"put": {
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "string", "minLength": 1}},
                    {"name": "tag", "in": "query", "schema": {"type": "string"}},
                    {"name": "api-version", "in": "query", "required": true, "schema": {"const": "2"}}
                ],
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Item"}}}},
                "responses": {"204": {"description": "ok"}}
            }},
            "/items": {"post": {
                "parameters": [{"name": "dry", "in": "query", "schema": {"type": "boolean"}}],
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Draft"}}}},
                "responses": {"204": {"description": "ok"}}
            }}
        },
        "components": {"schemas": {
            "Item": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]},
            "Draft": {"type": "object", "properties": {"name": {"type": "string"}}, "additionalProperties": false}
        }}
    });
    let maps = [
        // One member fills two slots; a member fills the slot pull fills with the one value
        // the parameter admits; the constant slot is the binding's own.
        (
            "named",
            "/items/{id}",
            "put",
            json!({"path": {"id": "key"}, "query": {"tag": "key", "api-version": "v"}, "body": "item"}),
        ),
        // The body gathers every other member, beside a member another slot names.
        (
            "gathered",
            "/items/{id}",
            "put",
            json!({"path": {"id": "id"}, "query": {"api-version": {"const": "2"}}, "body": "*"}),
        ),
        // A member the body's schema declares cannot be named by another slot as well.
        (
            "shadowed",
            "/items/{id}",
            "put",
            json!({"path": {"id": "name"}, "query": {"api-version": {"const": "2"}}, "body": "*"}),
        ),
        // Gathered alone, the input is the body.
        ("alone", "/items", "post", json!({"body": "*"})),
        // A closed body admits no member beside its own.
        (
            "closed",
            "/items",
            "post",
            json!({"query": {"dry": "dry"}, "body": "*"}),
        ),
    ];
    let mut operations = serde_json_compat::Map::new();
    let mut bindings = serde_json_compat::Map::new();
    for (key, path, method, input) in &maps {
        operations.insert((*key).to_owned(), json!({}));
        bindings.insert(
            format!("{key}.api"),
            json!({"operation": key, "source": "api", "data": {"path": path, "method": method, "input": input}}),
        );
    }
    let document = sdk::conformant(
        &json!({
            "openbindings": "0.2.0",
            "operations": operations,
            "sources": {"api": {"kind": KIND_31, "data": {"document": api.to_string()}}},
            "bindings": bindings
        })
        .to_string(),
    );
    let (result, _) = report(document.clone()).await;
    let input = |key: &str| {
        let entry = entry(&result, &format!("{key}.api"));
        assert_eq!(entry["status"], "stale", "{key}: {result}");
        entry["proposal"]["input"].clone()
    };
    assert_eq!(
        input("named"),
        json!({"type": "object", "properties": {
            "key": {"allOf": [{"type": "string", "minLength": 1}, {"type": "string"}]},
            "v": {"const": "2"},
            "item": {"$ref": "#/schemas/Item"}
        }, "required": ["item", "key", "v"], "additionalProperties": false})
    );
    assert_eq!(
        input("gathered"),
        json!({"allOf": [{"$ref": "#/schemas/Item"}, {"type": "object",
            "properties": {"id": {"type": "string", "minLength": 1}}, "required": ["id"]}]})
    );
    assert_eq!(input("alone"), json!({"$ref": "#/schemas/Draft"}));
    // The schemas the proposals refer to are added with them.
    let schemas = result["additions"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("Item") && schemas.contains_key("Draft"));
    // Taken, with those schemas, each input is current.
    let mut edits: Vec<_> = ["named", "gathered", "alone"]
        .into_iter()
        .map(|key| Edit::set(&["operations", key, "input"], value(&input(key))))
        .collect();
    edits.push(Edit::set(
        &["schemas"],
        value(&result["additions"]["schemas"]),
    ));
    let (taken, _) = report(edit(&document, &edits)).await;
    for key in ["named", "gathered", "alone"] {
        assert_eq!(
            entry(&taken, &format!("{key}.api"))["status"],
            "current",
            "{key}: {taken}"
        );
    }
    for key in ["shadowed", "closed"] {
        let entry = entry(&result, &format!("{key}.api"));
        assert_eq!(entry["status"], "unassessed", "{key}");
        assert_eq!(
            entry["reasonCode"],
            "openbindings.openapi.input-map-not-assessed"
        );
        assert!(
            entry["message"]
                .as_str()
                .unwrap()
                .contains("how the body's schema treats the members that other slots name"),
            "{entry}"
        );
    }
}

#[tokio::test]
async fn authored_maps_are_judged_around_what_pull_cannot_carry() {
    // An optional body this implementation cannot send, so it projects none, and a
    // response schema whose reference does not resolve here.
    let mut api = json!({
        "openapi": "3.1.2",
        "info": {"title": "Uploads", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/uploads": {"post": {
            "parameters": [{"name": "payload", "in": "query", "required": true, "schema": {"type": "string"}}],
            "requestBody": {"content": {"multipart/mixed": {"schema": {"type": "string"}}}},
            "responses": {"200": {
                "description": "Stored",
                "content": {"application/json": {"schema": {"$ref": "#/missing"}}}
            }}
        }}}
    });
    let document = |api: &Value| {
        sdk::conformant(
            &json!({
                "openbindings": "0.2.0",
                "operations": {"upload": {
                    "input": {"type": "object", "properties": {
                        "title": {"type": "string"}, "uploadData": {"type": "string"}
                    }, "required": ["title"], "additionalProperties": false},
                    "output": {"type": "object", "properties": {
                        "result": {"type": "object", "properties": {"id": {"type": "string"}}},
                        "id": {"type": "string"}
                    }, "required": ["result"], "additionalProperties": false}
                }},
                "sources": {"api": {"kind": KIND_31, "data": {"document": api.to_string()}}},
                "bindings": {"upload.api": {"operation": "upload", "source": "api", "data": {
                    "path": "/uploads", "method": "post", "responseMedia":"application/json",
                    "input": {"query": {"payload": "title"}, "body": "uploadData"},
                    "output": {"body": "result", "header": {"X-Id": "id"}}
                }}}
            })
            .to_string(),
        )
    };
    let unsent = "Pull leaves the operation's input member uploadData unjudged, because it cannot send the optional request body.";
    let lossy = "Pull leaves the operation's output member result unjudged, because it leaves out some source constraints.";
    // Only the members pull cannot judge differ: unassessed, naming each.
    let (result, pulled) = report(document(&api)).await;
    let upload = entry(&result, "upload.api");
    assert_eq!(upload["status"], "unassessed", "{result}");
    assert_eq!(
        upload["reasonCode"],
        "openbindings.openapi.only-unjudged-members"
    );
    assert_eq!(
        upload["message"],
        format!("Pull found no difference outside the unjudged members. {unsent} {lossy}")
    );
    assert!(!pulled.complete());
    // A change to what it can judge is proposed, keeping the operation's own schema for
    // each member it cannot, and the entry still names them.
    api["paths"]["/uploads"]["post"]["parameters"][0]["schema"]["maxLength"] = json!(64);
    let (result, pulled) = report(document(&api)).await;
    let upload = entry(&result, "upload.api");
    assert_eq!(upload["status"], "stale", "{result}");
    assert_eq!(upload["change"], "breaking");
    assert_eq!(
        upload["proposal"],
        json!({"input": {"type": "object", "properties": {
            "title": {"type": "string", "maxLength": 64}, "uploadData": {"type": "string"}
        }, "required": ["title"], "additionalProperties": false}})
    );
    assert_eq!(
        upload["message"],
        format!("The operation's input adds \"/properties/title/maxLength\". {unsent} {lossy}")
    );
    assert!(pulled.complete());
}

#[tokio::test]
async fn response_content_type_declarations_do_not_create_a_missing_header_notice() {
    let required = json!({"schema":{"type":"string"},"required":true});
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let mut paths = serde_json_compat::Map::new();
        for (op, headers) in [
            ("plain", json!({})),
            ("media", json!({"Content-Type":required})),
            (
                "alias",
                json!({"CoNtEnT-TyPe":{"$ref":"#/components/headers/Field"}}),
            ),
            (
                "optional",
                json!({"content-type":{"schema":{"type":"string"}}}),
            ),
            ("etag", json!({"ETag":required})),
            ("similar", json!({"X-Content-Type":required})),
            ("both", json!({"Content-Type":required,"ETag":required})),
            ("cookie", json!({"Set-Cookie":required})),
            (
                "mixed",
                json!({"Content-Type":required,"Set-Cookie":required}),
            ),
        ] {
            paths.insert(format!("/{op}"),json!({"get":{"operationId":op,"responses":{"200":{"description":"OK","headers":headers}}}}));
        }
        let api = json!({"openapi":version,"info":{"title":"Metadata","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":paths,
            "components":{"headers":{"Field":required}}});
        let offer = Offer::new(&pulled(kind, &api.to_string()).await);
        let loss = "openbindings.openapi.response-headers-not-projected";
        assert_eq!(offer.losses("etag"), [loss]);
        assert_eq!(
            offer.loss_entries("etag")[0]["details"]["remedy"]["target"],
            "/output/header"
        );
        assert_eq!(offer.loss_entries("both"), offer.loss_entries("etag"));
        assert_eq!(offer.loss_entries("similar"), offer.loss_entries("etag"));
        assert_eq!(offer.losses("cookie"), [loss]);
        assert!(offer.loss_entries("cookie")[0]["details"]["remedy"].is_null());
        assert_eq!(offer.loss_entries("mixed"), offer.loss_entries("cookie"));
        for op in ["plain", "media", "alias", "optional"] {
            assert!(offer.loss_entries(op).is_empty(), "{version} {op}");
        }
    }
}

#[tokio::test]
async fn a_mapped_content_type_uses_the_actual_response_without_a_presence_guarantee() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let document = |name: &str, output: Value| {
            let declared = if name == "Content-Type" {
                "cOntEnT-tYpe"
            } else {
                name
            };
            let api = json!({
                "openapi":version,"info":{"title":"Metadata","version":"1"},
                "servers":[{"url":"https://example.test"}],
                "components":{"headers":{"Field":{"schema":{"type":"string"},"required":true}}},
                "paths":{"/read":{"get":{"operationId":"read","responses":{"200":{
                    "description":"OK","headers":{(declared):{"$ref":"#/components/headers/Field"}}
                }}}}}
            });
            sdk::conformant(&json!({
                "openbindings":"0.2.0",
                "operations":{"read":{"input":{"type":"object","properties":{},"additionalProperties":false},"output":output}},
                "sources":{"api":{"kind":kind,"data":{"document":api.to_string()}}},
                "bindings":{"read.api":{"operation":"read","source":"api","data":{
                    "path":"/read","method":"get","input":{},"output":{"header":{(name):"field"}}
                }}}
            }).to_string())
        };
        let optional = json!({"type":"object","properties":{"field":{"type":"string"}},"additionalProperties":false});
        let mut required = optional.clone();
        required["required"] = json!(["field"]);
        let mapped = document("Content-Type", optional.clone());
        for (media, expected) in [
            (None, json!({})),
            (Some("text/plain"), json!({"field":"text/plain"})),
        ] {
            let (wire, values) = run(&mapped, "read", "{}", None, reply(200, media, "")).await;
            assert_eq!(wire.target, "https://example.test/read");
            assert_eq!(values.len(), 1);
            assert_eq!(parse(&values[0]), expected);
        }
        let (result, _) = report(document("X-Note", required.clone())).await;
        assert_eq!(entry(&result, "read.api")["status"], "current");
        let (result, _) = report(document("X-Note", optional.clone())).await;
        assert_eq!(entry(&result, "read.api")["proposal"]["output"], required);
        let (result, _) = report(mapped).await;
        assert_eq!(entry(&result, "read.api")["status"], "current");
        let (result, _) = report(document("Content-Type", required)).await;
        let held = entry(&result, "read.api");
        assert_eq!(held["status"], "stale");
        assert_eq!(held["change"], "breaking");
        assert_eq!(held["proposal"]["output"], optional);
    }
}

#[tokio::test]
async fn an_output_map_gives_an_object_of_the_content_and_header_fields() {
    let mut api = json!({
        "openapi": "3.1.2",
        "info": {"title": "Notes", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {
            "/notes/{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                "responses": {"200": {
                    "description": "The note",
                    "headers": {
                        "ETag": {"$ref": "#/components/headers/ETag"},
                        "X-Note": {"schema": {"type": "string"}},
                        "Set-Cookie": {"required": true, "schema": {"type": "string"}}
                    },
                    "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Note"}}}
                }}
            }},
            "/maybe": {"get": {"responses": {
                "200": {"description": "A note", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Note"}}}},
                "204": {"description": "None"}
            }}}
        },
        "components": {
            "headers": {"ETag": {"required": true, "schema": {"type": "string"}}},
            "schemas": {"Note": {"type": "object", "properties": {"title": {"type": "string"}}}}
        }
    });
    let note = |output: Value| json!({"path": "/notes/{id}", "method": "get", "responseMedia":"application/json", "input": {"path": {"id": "id"}}, "output": output});
    let maybe = |output: Value| json!({"path": "/maybe", "method": "get", "responseMedia":"application/json", "input": {}, "output": output});
    let maps = [
        // The content under its member, beside each header field's; the response view
        // never holds `set-cookie`, so its member is never required.
        (
            "named",
            note(
                json!({"body": "note", "header": {"ETag": "etag", "X-Note": "remark", "Set-Cookie": "cookie"}}),
            ),
        ),
        // The content's members beside a header field's.
        (
            "spread",
            note(json!({"body": "*", "header": {"ETag": "etag"}})),
        ),
        // A header member the content's schema declares too.
        (
            "shadowed",
            note(json!({"body": "*", "header": {"ETag": "title"}})),
        ),
        // Content not every success response declares.
        ("optional", maybe(json!({"body": "note"}))),
        ("uncertain", maybe(json!({"body": "*"}))),
    ];
    let mut operations = serde_json_compat::Map::new();
    let mut bindings = serde_json_compat::Map::new();
    // The input each note binding's map gives, so only outputs are proposed.
    let id = json!({"type": "object", "properties": {"id": {"type": "string"}},
        "required": ["id"], "additionalProperties": false});
    for (key, data) in &maps {
        let operation = if data["path"] == "/maybe" {
            json!({"input": {"type": "object", "properties": {}, "additionalProperties": false}})
        } else {
            json!({"input": id})
        };
        operations.insert((*key).to_owned(), operation);
        bindings.insert(
            format!("{key}.api"),
            json!({"operation": key, "source": "api", "data": data}),
        );
    }
    let document = |api: &Value| {
        sdk::conformant(
            &json!({
                "openbindings": "0.2.0",
                "operations": operations,
                "sources": {"api": {"kind": KIND_31, "data": {"document": api.to_string()}}},
                "bindings": bindings
            })
            .to_string(),
        )
    };
    let original = document(&api);
    let (result, _) = report(original.clone()).await;
    let notices = &entry(&result, "named.api")["notices"];
    assert_eq!(notices.as_array().unwrap().len(), 1);
    assert_eq!(
        notices[0]["code"],
        "openbindings.openapi.output-header-unexposed"
    );
    assert_eq!(notices[0]["details"]["header"], "Set-Cookie");
    assert_eq!(
        notices[0]["message"],
        r#"The response view always omits the header "Set-Cookie", so it cannot supply the output member "cookie" (OA31-123). No declared cookie API key can send the cookie back. Correct binding data at "/output/header/Set-Cookie"."#
    );
    assert_eq!(
        entry(&result, "spread.api")["notices"][0]["code"],
        "openbindings.openapi.response-cookie-not-projected"
    );
    let output = |key: &str| {
        let entry = entry(&result, &format!("{key}.api"));
        assert_eq!(entry["status"], "stale", "{key}: {result}");
        entry["proposal"]["output"].clone()
    };
    // An output where the operation declares none only adds to what callers receive.
    for key in ["named", "spread", "optional"] {
        assert_eq!(entry(&result, &format!("{key}.api"))["change"], "dangerous");
    }
    let string = json!({"type": "string"});
    assert_eq!(
        output("named"),
        json!({"type": "object", "properties": {
            "note": {"$ref": "#/schemas/Note"}, "etag": string, "remark": string, "cookie": string
        }, "required": ["note", "etag"], "additionalProperties": false})
    );
    assert_eq!(
        output("spread"),
        json!({"allOf": [{"$ref": "#/schemas/Note"}, {"type": "object",
            "properties": {"etag": string}, "required": ["etag"]}]})
    );
    assert_eq!(
        output("optional"),
        json!({"type": "object", "properties": {"note": {"$ref": "#/schemas/Note"}},
            "additionalProperties": false})
    );
    for (key, why) in [
        (
            "shadowed",
            "how the content's schema treats the header members",
        ),
        ("uncertain", "not every success response declares any"),
    ] {
        let entry = entry(&result, &format!("{key}.api"));
        assert_eq!(entry["status"], "unassessed", "{key}");
        assert_eq!(entry["reasonCode"], "openbindings.openapi.output-adapted");
        assert!(entry["message"].as_str().unwrap().contains(why), "{entry}");
    }
    // Taken, each output is current, and so is one a `failure` key leaves the 2xx's.
    let mut edits = vec![Edit::set(
        &["schemas"],
        value(&result["additions"]["schemas"]),
    )];
    for key in ["named", "spread", "optional"] {
        edits.push(Edit::set(
            &["operations", key, "output"],
            value(&output(key)),
        ));
    }
    edits.push(Edit::set(
        &["bindings", "named.api", "data", "failure"],
        value(&json!(["404"])),
    ));
    let applied = edit(&original, &edits);
    let (result, pulled) = report(applied.clone()).await;
    for key in ["named", "spread", "optional"] {
        assert_eq!(
            entry(&result, &format!("{key}.api"))["status"],
            "current",
            "{key}: {result}"
        );
    }
    assert!(!pulled.complete());
    // When the description no longer requires ETag, its member is optional now.
    api["components"]["headers"]["ETag"]["required"] = json!(false);
    let (result, _) = report(described(&applied, &api)).await;
    let spread = entry(&result, "spread.api");
    assert_eq!(spread["status"], "stale", "{result}");
    assert_eq!(spread["change"], "breaking");
    assert!(
        spread["proposal"]["output"]["allOf"][1]
            .get("required")
            .is_none()
    );
    // Beside `failure`, a changed output is not judged.
    assert_eq!(
        entry(&result, "named.api")["reasonCode"],
        "openbindings.openapi.output-adapted"
    );
}

#[tokio::test]
async fn a_changed_constant_is_classified_on_its_own() {
    // The API moves to a new `api-version` and adds an optional parameter. The input only
    // gains an optional member, but every request now carries another constant.
    let document = adopted(KIND_31, STORAGE).await;
    let mut api = parse(STORAGE);
    api["components"]["parameters"]["ApiVersion"]["schema"]["enum"] = json!(["2025-01-01"]);
    let path = "/subscriptions/{subscriptionId}/resourceGroups/{resourceGroupName}/providers/Example.Storage/accounts/{accountName}";
    api["paths"][path]["delete"]["parameters"] =
        json!([{"name": "force", "in": "query", "schema": {"type": "boolean"}}]);
    let (result, _) = report(described(&document, &api)).await;
    let delete = entry(&result, "StorageAccounts_Delete.api");
    assert_eq!(delete["status"], "stale", "{result}");
    assert_eq!(delete["change"], "dangerous");
    assert_eq!(
        delete["proposal"]["data"]["input"]["query"]["api-version"],
        json!({"const": "2025-01-01"})
    );
    // Without the new parameter only the constant changes, which is as dangerous.
    let get = entry(&result, "StorageAccounts_GetProperties.api");
    assert_eq!(get["status"], "stale");
    assert_eq!(get["change"], "dangerous");
}

#[tokio::test]
async fn removing_the_body_and_its_media_requires_an_author_edit() {
    // An authored member map with a body slot and `media`, for a target that has since
    // lost its request body.
    let api = json!({
        "openapi": "3.1.2",
        "info": {"title": "Pets", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/pets/{petId}": {"post": {
            "parameters": [{"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    let document = sdk::conformant(
        &json!({
            "openbindings": "0.2.0",
            "operations": {"update": {"input": {
                "type": "object",
                "properties": {"custom": {"type": "string"}, "payload": {}},
                "required": ["custom"]
            }}},
            "sources": {"api": {"kind": KIND_31, "data": {"document": api.to_string()}}},
            "bindings": {"update.api": {"operation": "update", "source": "api", "data": {
                "path": "/pets/{petId}", "method": "post", "media": "application/json",
                "input": {"path": {"petId": "custom"}, "body": "payload"}
            }}}
        })
        .to_string(),
    );
    let (result, _) = report(document.clone()).await;
    let update = entry(&result, "update.api");
    // A binding-only proposal can be included in a bulk apply even when the
    // source considers it breaking. Do not offer to erase the authored slots.
    assert_eq!(update["status"], "unassessed", "{result}");
    assert_eq!(update["reasonCode"], "openbindings.openapi.media-unmatched");
    assert_eq!(update["details"]["remedy"]["target"], "/media");
    assert!(
        update["message"]
            .as_str()
            .unwrap()
            .contains("no request body")
    );
    assert!(update.get("proposal").is_none());

    // The author explicitly opts into the new bodyless request.
    let authored =
        json!({"path": "/pets/{petId}", "method": "post", "input": {"path": {"petId": "custom"}}});
    let applied = edit(
        &document,
        &[Edit::set(
            &["bindings", "update.api", "data"],
            value(&authored),
        )],
    );
    let (wire, values) = run(
        &applied,
        "update",
        r#"{"custom":"7"}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(
        (wire.method.as_str(), wire.target.as_str()),
        ("POST", "https://api.example.test/pets/7")
    );
    assert!(wire.body.is_none() && values.is_empty());

    // A newly required payload gets a slot beside the author's path member.
    let mut amended = api;
    amended["paths"]["/pets/{petId}"]["post"]["requestBody"] = json!({
        "required": true, "content": {"application/json": {"schema": {"type":"string"}}}
    });
    let changed = edit(
        &applied,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data", "document"],
            value(&amended),
        )],
    );
    let (result, _) = report(changed).await;
    let proposal = &entry(&result, "update.api")["proposal"];
    assert_eq!(
        proposal["data"]["input"],
        json!({"path":{"petId":"custom"},"body":"payload"})
    );
    assert_eq!(
        proposal["input"]["properties"]["payload"],
        json!({"type":"string"})
    );
    assert!(
        proposal["input"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("payload"))
    );
}

#[tokio::test]
async fn adapted_responses_and_native_inputs_are_the_authors() {
    let document = adopted(KIND_31, ISSUES).await;
    let changed = edit(
        &document,
        &[
            // An output an author widened to the 404 its binding maps.
            Edit::set(
                &["operations", "issues_create", "output"],
                value(
                    &json!({"anyOf": [{"$ref": "#/schemas/issue"}, {"$ref": "#/schemas/basic-error-404"}]}),
                ),
            ),
            Edit::set(
                &["schemas", "basic-error-404"],
                value(&json!({"type": "object"})),
            ),
            Edit::set(
                &["bindings", "issues_create.api", "data", "failure"],
                value(&json!(["404"])),
            ),
            // A binding passing its input as the native request, with a `media` the target
            // no longer declares: the request body could not be sent.
            Edit::set(
                &["bindings", "native"],
                value(&json!({"operation": "issues_lock", "source": sdk::SOURCE,
                    "data": {"path": "/repos/{owner}/{repo}/issues/{issue_number}/lock", "method": "put", "media": "application/xml"}})),
            ),
        ],
    );
    let (result, _) = report(changed).await;
    assert_eq!(
        entry(&result, "issues_create.api")["reasonCode"],
        "openbindings.openapi.output-adapted"
    );
    let native = entry(&result, "native");
    // A replacement would use a different encoder for the same native input.
    assert_eq!(native["status"], "unassessed", "{native}");
    assert_eq!(native["reasonCode"], "openbindings.openapi.media-unmatched");
    assert_eq!(native["details"]["remedy"]["target"], "/media");
    assert!(
        native["message"]
            .as_str()
            .unwrap()
            .contains("application/xml")
    );
    assert!(native.get("proposal").is_none());
}

#[tokio::test]
async fn referenced_form_schemas_and_members_serialize_like_inline_declarations() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
            let item = if kind == KIND_30 {
                // OA30-010 ignores the sibling, including a contradictory type.
                json!({"$ref":"#/components/schemas/Item~1name~0", "type":"integer"})
            } else {
                // OA31-079 reads the referenced type together with its nullable sibling.
                json!({"$ref":"#/components/schemas/Item~1name~0", "type":["null", "string"]})
            };
            let doc = json!({
                "openapi":version, "info":{"title":"Forms","version":"1"},
                "servers":[{"url":"https://form.example.test"}],
                "paths":{"/send":{"post":{"operationId":"send",
                    "requestBody":{"required":true,"content":{media:{
                        "schema":{"$ref":"#/components/schemas/Form"},
                        "encoding":{"file":{"contentType":"application/octet-stream"}}
                    }}}, "responses":{"204":{"description":"empty"}}
                }}, "/json":{"post":{"operationId":"sendJson",
                    "requestBody":{"required":true,"content":{"application/json":{
                        "schema":{"$ref":"#/components/schemas/Envelope"}
                    }}}, "responses":{"204":{"description":"empty"}}
                }}},
                "components":{"schemas":{
                    "Form":{"$ref":"#/components/schemas/Envelope"},
                    "Envelope":{"type":"object","properties":{
                        "names":{"$ref":"#/components/schemas/Names"},
                        "file":{"type":"string"}
                    }},
                    "Names":{"type":"array","items":item}, "Item/name~":{"type":"string"}
                }}
            });
            let pulled = pulled(kind, &doc.to_string()).await;
            let offer = Offer::new(&pulled);
            assert_eq!(
                offer.data("send")["input"],
                json!({"body":"payload"}),
                "{kind} {media}"
            );
            // The form's wire encoding affects this input alone, even when the body schema is shared.
            let body = &offer.operation("send")["input"]["properties"]["payload"];
            assert_eq!(body["properties"]["file"]["contentEncoding"], "base64");
            assert_eq!(
                offer.schema("Envelope")["properties"]["file"],
                json!({"type":"string"})
            );
            let (wire, _) = run(
                &pulled.document,
                "send",
                r#"{"payload":{"names":["a b","c"],"file":"QQ=="}}"#,
                None,
                reply(204, None, ""),
            )
            .await;
            if media == "application/x-www-form-urlencoded" {
                assert_eq!(wire.text(), Some("file=QQ%3D%3D&names=a+b&names=c"));
            } else {
                let boundary = wire
                    .header("content-type")
                    .unwrap()
                    .strip_prefix("multipart/form-data; boundary=")
                    .unwrap();
                assert_eq!(wire.text(), Some(format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\nA\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"names\"\r\nContent-Type: text/plain\r\n\r\na b\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"names\"\r\nContent-Type: text/plain\r\n\r\nc\r\n--{boundary}--\r\n"
                ).as_str()));
            }
        }
    }
}

/// The held operation determines the effect of a proposed edit to a named schema.
/// Check membership before reading a single label. In particular a second use
/// can supply a genuine witness even when the first one reverses inclusion.
async fn named_predicate_change(
    upper_zero: bool,
    positive_use: bool,
    replace_type: bool,
    double: bool,
) {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let alias = json!({"$ref":"#/components/schemas/Alias"});
        let mut predicate = if upper_zero {
            json!({"type":"array","contains":alias,"minContains":0,"maxContains":0})
        } else {
            json!({"type":"object","not":alias})
        };
        if double {
            predicate = json!({"type":"object","not":predicate});
        }
        let post = |name: &str, schema: Value| {
            json!({
                "post":{"operationId":name,
                    "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                    "responses":{"200":{"description":"ok"}}}
            })
        };
        let mut api = json!({"openapi":version,"info":{"title":"Predicates","version":"1"},
        "servers":[{"url":"https://example.test"}],
        "paths":{"/inspect":post("inspect",json!({"$ref":"#/components/schemas/Outer"}))},
        "components":{"schemas":{
            "Outer":{"type":"object","properties":{"record":predicate},"required":["record"]},
            "Alias":{"$ref":"#/components/schemas/A"},
            "A":{"type":"object","properties":{"id":{"type":"integer"}}}
        }}});
        if positive_use {
            api["paths"]["/use"] = post("consume", json!({"$ref":"#/components/schemas/A"}));
        }
        let held = adopted(kind, &api.to_string()).await;
        api["components"]["schemas"]["A"]["required"] = json!(["id"]);
        if replace_type {
            api["components"]["schemas"]["A"]["properties"]["id"]["type"] = json!("string");
        }
        let fresh = adopted(kind, &api.to_string()).await;
        let accepts = |doc: &ConformantDocument, x: Value| {
            let record = if upper_zero { json!([x]) } else { x };
            satisfies(
                doc,
                "inspect",
                false,
                &json!({"payload":{"record":record}}).to_string(),
            )
        };
        for (sample, before, after) in [
            (json!({}), double, !double),
            (json!({"id":1}), double, double != replace_type),
            (json!({"id":"x"}), !double, double == replace_type),
        ] {
            assert_eq!(accepts(&held, sample.clone()), before, "{version} held");
            assert_eq!(accepts(&fresh, sample), after, "{version} fresh");
        }
        if positive_use {
            assert!(satisfies(&held, "consume", false, r#"{"payload":{}}"#));
            assert!(!satisfies(&fresh, "consume", false, r#"{"payload":{}}"#));
        }
        let (result, prospective) = report(described(&held, &api)).await;
        assert_eq!(accepts(&prospective.document, json!({})), double);
        assert_eq!(entry(&result, "inspect.api")["status"], "current");
        let row = entry(&result, "A");
        assert_eq!(row["status"], "stale", "{version} {row}");
        assert_eq!(row["proposal"]["schema"]["required"], json!(["id"]));
        let expected = if positive_use || replace_type || double {
            "breaking"
        } else {
            "dangerous"
        };
        assert_eq!(row["change"], expected, "{version} {row}");
    }
}

#[tokio::test]
async fn a_required_member_only_under_negation_widens_input() {
    named_predicate_change(false, false, false, false).await;
}

#[tokio::test]
async fn a_required_member_only_under_zero_matches_widens_input() {
    named_predicate_change(true, false, false, false).await;
}

#[tokio::test]
async fn another_positive_use_keeps_a_breaking_named_proposal() {
    for zero in [false, true] {
        named_predicate_change(zero, true, false, false).await;
    }
}

#[tokio::test]
async fn a_changed_property_type_can_still_break_negated_input() {
    for zero in [false, true] {
        named_predicate_change(zero, false, true, false).await;
    }
}

#[tokio::test]
async fn nested_negations_keep_a_breaking_named_proposal() {
    named_predicate_change(false, false, false, true).await;
}

#[tokio::test]
async fn stale_schemas_use_the_compatibility_direction_of_each_slot() {
    let object = json!({"type":"object","additionalProperties":false,
        "properties":{"n":{"type":"string"}}});
    let mut required = object.clone();
    required["required"] = json!(["n"]);
    let mut typed = object.clone();
    typed["properties"]["n"]["type"] = json!("integer");
    let mut added = object.clone();
    added["properties"]["lot"] = json!({"type":"integer"});
    let mut annotated = object.clone();
    annotated["description"] = json!("Warehouse lot.");
    for named in [false, true] {
        for (input, output) in [(true, false), (false, true), (true, true)] {
            let description = |schema: &Value| {
                let mut api = json!({"openapi":"3.1.0","info":{"title":"Lots","version":"1"},
                    "servers":[{"url":"https://lots.example"}],
                    "paths":{"/lots":{"post":{"operationId":"lots","responses":{"200":{"description":"ok"}}}}}});
                let reference = json!({"$ref":"#/components/schemas/Lot"});
                let slot = if named {
                    api["components"]["schemas"]["Lot"] = schema.clone();
                    &reference
                } else {
                    schema
                };
                let operation = &mut api["paths"]["/lots"]["post"];
                if input {
                    operation["requestBody"] =
                        json!({"required":true,"content":{"application/json":{"schema":slot}}});
                }
                if output {
                    operation["responses"]["200"]["content"] =
                        json!({"application/json":{"schema":slot}});
                }
                api
            };
            let document = adopted(KIND_31, &description(&object).to_string()).await;
            for (schema, change) in [
                (&typed, Some("breaking")),
                (
                    &required,
                    Some(if input { "breaking" } else { "dangerous" }),
                ),
                (&added, Some("dangerous")),
                (&annotated, None),
            ] {
                let (result, _) = report(described(&document, &description(schema))).await;
                let row = entry(&result, if named { "Lot" } else { "lots.api" });
                assert_eq!(
                    row["change"].as_str(),
                    change,
                    "input {input} output {output} named {named}: {row}"
                );
                assert_eq!(
                    row["status"],
                    if change.is_some() { "stale" } else { "current" }
                );
                if named {
                    assert_eq!(entry(&result, "lots.api")["status"], "current");
                }
            }
        }
    }
}

#[tokio::test]
async fn requiring_or_removing_a_nested_named_schema_member_is_breaking() {
    let mut api = parse(STORAGE);
    api["components"]["schemas"]["Sku"]["properties"]["lot"] =
        json!({"type":"object","properties":{"n":{"type":"integer"}}});
    let document = adopted(KIND_31, &api.to_string()).await;
    for (next, keyword) in [
        (
            json!({"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]}),
            "required",
        ),
        (json!({"type":"object","properties":{}}), "properties/n"),
    ] {
        api["components"]["schemas"]["Sku"]["properties"]["lot"] = next;
        let (result, _) = report(described(&document, &api)).await;
        let row = entry(&result, "Sku");
        assert_eq!(row["change"], "breaking", "{row}");
        assert!(
            row["message"]
                .as_str()
                .unwrap()
                .contains(&format!("/properties/lot/{keyword}")),
            "{row}"
        );
    }
}

#[tokio::test]
async fn the_first_optional_property_of_a_closed_named_schema_is_dangerous() {
    let mut api = parse(STORAGE);
    api["components"]["schemas"]["Sku"] = json!({"type":"object","additionalProperties":false});
    let document = adopted(KIND_31, &api.to_string()).await;
    api["components"]["schemas"]["Sku"]["properties"] = json!({"lot":{"type":"integer"}});
    let (result, _) = report(described(&document, &api)).await;
    let row = entry(&result, "Sku");
    assert_eq!(row["change"], "dangerous", "{row}");
    assert!(row["message"].as_str().unwrap().contains("/properties/lot"));
}

#[tokio::test]
async fn shared_outputs_compare_selectors_with_the_declared_parameters() {
    let full = "application/json; charset=utf-8";
    let vendor = "application/vnd.inventory+json; charset=utf-8";
    let conflict = "application/json; charset=us-ascii";
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let item = json!({"schema":{"type":"object"}});
        let api = json!({"openapi":version,"info":{"title":"Inventory","version":"9"},
            "paths":{"/item":{"get":{"operationId":"item","responses":{"200":{
                "description":"item","content":{(full):item,(vendor):item}
            }}}}}
        });
        let fresh = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&fresh);
        assert!(offer.data("item").get("responseMedia").is_none());
        for selector in ["application/json", full, conflict] {
            let held = edit(
                &fresh.document,
                &[Edit::set(
                    &["bindings", "item.api", "data", "responseMedia"],
                    value(&json!(selector)),
                )],
            );
            let (result, _) = report(held).await;
            let row = entry(&result, "item.api");
            assert_eq!(row["status"], "stale", "{selector}: {row}");
            assert_eq!(row["proposal"], json!({"data":offer.data("item")}));
            let message = row["message"].as_str().unwrap();
            if selector == conflict {
                assert_eq!(
                    row["notices"][0]["code"],
                    "openbindings.openapi.response-media-unmatched"
                );
                assert!(!message.contains("every success media type"));
            } else {
                assert!(row.get("notices").is_none(), "{row}");
                assert!(message.contains("Every success media type gives the same output"));
                assert!(message.contains(&format!(r#"removing responseMedia "{selector}""#)));
            }
        }
    }
}

#[tokio::test]
async fn equal_success_outputs_accept_either_media_and_propose_removing_a_selector() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")] {
        let api = json!({"openapi":version,"info":{"title":"Files","version":"1"},
        "servers":[{"url":"https://example.test"}],
        "paths":{"/image":{"get":{"operationId":"image","responses":{"200":{
            "description":"image","content":{"image/png":{},"image/jpeg":{"schema":{"type":"string"}}}
        }}}}}});
        let pulled = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&pulled);
        assert!(offer.data("image").get("responseMedia").is_none());
        assert_eq!(
            offer.operation("image")["output"],
            json!({"type":"string","contentEncoding":"base64"})
        );
        assert!(
            !offer
                .losses("image")
                .contains(&"openbindings.openapi.response-media-chosen".to_owned())
        );
        for media in ["image/png", "image/jpeg"] {
            let (wire, values) = run(
                &pulled.document,
                "image",
                "{}",
                None,
                reply(200, Some(media), "abc"),
            )
            .await;
            assert_eq!(wire.header("accept"), Some("image/jpeg, image/png"));
            assert_eq!(values, [r#""YWJj""#]);
            let held = edit(
                &pulled.document,
                &[Edit::set(
                    &["bindings", "image.api", "data", "responseMedia"],
                    value(&json!(media)),
                )],
            );
            let (result, _) = report(held.clone()).await;
            let row = entry(&result, "image.api");
            assert_eq!(row["status"], "stale", "{result}");
            assert_eq!(row["proposal"], json!({"data": offer.data("image")}));
            let reason = row["message"].as_str().unwrap();
            assert!(reason.contains("Every success media type gives the same output"));
            assert!(reason.contains(&format!(r#"removing responseMedia "{media}""#)));
            let (wire, _) = run(&held, "image", "{}", None, reply(200, Some(media), "abc")).await;
            assert_eq!(wire.header("accept"), Some(media));
        }
    }
}

#[tokio::test]
async fn a_second_inventory_representation_changes_an_existing_binding() {
    let json_media = "application/json";
    let vendor_media = "application/vnd.inventory+json";
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.0"), (KIND_32, "3.2.0")] {
        let item = json!({"schema":{"type":"object","properties":{"sku":{"type":"string"}}}});
        let mut api = json!({"openapi":version,"info":{"title":"Inventory","version":"8"},
            "servers":[{"url":"https://inventory.example.test"}],
            "paths":{"/items/{id}":{"get":{"operationId":"getItem","parameters":[
                {"in":"path","name":"id","required":true,"schema":{"type":"string"}}
            ],"responses":{"200":{"description":"item","content":{json_media:item}}}}}}
        });
        let v8 = pulled(kind, &api.to_string()).await;
        let binding = "getItem.api";
        assert_eq!(Offer::new(&v8).data("getItem")["responseMedia"], json_media);
        api["paths"]["/items/{id}"]["get"]["responses"]["200"]["content"][vendor_media] = item;
        for authored in [false, true] {
            let mut doc = described(&v8.document, &api);
            if authored {
                // A native request with an authored extension uses the wire repair path.
                doc = edit(
                    &doc,
                    &[
                        Edit::remove(&["bindings", binding, "data", "input"]),
                        Edit::set(
                            &["bindings", binding, "data", "x-note"],
                            value(&json!("inventory")),
                        ),
                    ],
                );
            }
            let (result, _) = report(doc.clone()).await;
            let row = entry(&result, binding);
            assert_eq!(row["status"], "stale", "{row}");
            let repair = &row["proposal"]["data"];
            assert!(repair.get("responseMedia").is_none());
            assert_eq!(repair.get("input").is_none(), authored);
            assert_eq!(repair.get("x-note").is_some(), authored);
            let applied = edit(
                &doc,
                &[Edit::set(&["bindings", binding, "data"], value(repair))],
            );
            let (wire, values) = run(
                &applied,
                "getItem",
                if authored {
                    r#"{"path":{"id":"vnd"}}"#
                } else {
                    r#"{"id":"vnd"}"#
                },
                None,
                reply(200, Some(vendor_media), r#"{"sku":"v"}"#),
            )
            .await;
            assert_eq!(
                wire.header("accept"),
                Some("application/json, application/vnd.inventory+json")
            );
            assert_eq!(values, [r#"{"sku":"v"}"#]);
        }
        // A genuinely different vendor output retains the declared selector.
        api["paths"]["/items/{id}"]["get"]["responses"]["200"]["content"][vendor_media]["schema"] =
            json!({"type":"string"});
        let (result, _) = report(described(&v8.document, &api)).await;
        assert_eq!(entry(&result, binding)["status"], "current", "{result}");
    }
}

#[tokio::test]
async fn media_must_agree_on_the_projected_schema_and_its_reading() {
    let mut api = json!({"openapi":"3.1.2","info":{"title":"Files","version":"1"},"paths":{}});
    let string = json!({"schema":{"type":"string"}});
    for (path, content) in [
        (
            "same",
            json!({"application/json":string,"application/vendor+json":string}),
        ),
        (
            "schema",
            json!({"application/json":string,"application/vendor+json":{"schema":{"type":"integer"}}}),
        ),
        (
            "reader",
            json!({"application/json":string,"text/plain":string}),
        ),
        (
            "charset",
            json!({"text/plain":string,"text/plain; charset=us-ascii":string}),
        ),
    ] {
        api["paths"][format!("/{path}")] = json!({"get":{"operationId":path,"responses":{"200":{"description":"file","content":content}}}});
    }
    api["paths"]["/suffix"] = json!({"get":{"operationId":"suffix","responses":{
        "200":{"description":"json","content":{"application/json":{},"application/*+json":{}}}
    }}});
    api["paths"]["/separate"] = json!({"get":{"operationId":"separate","responses":{
        "200":{"description":"jpeg","content":{"image/jpeg":{}}},
        "201":{"description":"png","content":{"image/png":{}}}
    }}});
    let result = pulled(KIND_31, &api.to_string()).await;
    let offer = Offer::new(&result);
    assert_eq!(offer.data("separate")["responseMedia"], "image/jpeg");
    assert!(offer.data("same").get("responseMedia").is_none());
    assert!(offer.data("suffix").get("responseMedia").is_none());
    for key in ["schema", "reader"] {
        assert_eq!(offer.data(key)["responseMedia"], "application/json");
    }
    assert_eq!(offer.data("charset")["responseMedia"], "text/plain");
}

#[tokio::test]
async fn both_kinds_select_json_and_refuse_an_ndjson_success() {
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.0")] {
        check_selected_json(kind, version).await;
    }
}

#[tokio::test]
async fn a_sequential_response_is_refused_in_one_well_formed_sentence() {
    let api = json!({"openapi":"3.2.0","info":{"title":"Media","version":"1"},
        "servers":[{"url":"https://stream.example"}],"paths":{"/items":{"get":{"operationId":"items",
            "responses":{"200":{"description":"ok"}}}}}});
    let pulled = pulled(KIND_32, &api.to_string()).await;
    // Mixed multipart stays unreadable under 3.2 (S32-009); an event stream is read.
    let provider = OpenApi::default().with_transport(host(
        Seen::default(),
        reply(
            200,
            Some("multipart/mixed; boundary=B"),
            "--B\r\nContent-Type: text/plain\r\n\r\nhello\r\n--B--\r\n",
        ),
    ));
    let request = BindingRequest::new(pulled.document.clone(), "items.api");
    let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
    assert_eq!(
        result.unwrap_err().code(),
        openbindings_openapi::CODE_RESPONSE
    );
    let sentence = diagnostic.unwrap().to_string();
    assert!(
        sentence.contains("because this sequential representation cannot be read (OA32-021)"),
        "{sentence}"
    );
}

async fn check_selected_json(kind: &str, version: &str) {
    let mut api = json!({"openapi":version,"info":{"title":"Media","version":"1"},
    "servers":[{"url":"https://wild.example"}],"paths":{"/items":{"get":{"operationId":"items","responses":{
        "200":{"description":"ok","content":{"application/x-ndjson":{},"application/json":{"schema":{"type":"object"}}}},
        "404":{"description":"missing","content":{"application/problem+json":{}}}
    }}}}});
    api["paths"]["/items"]["head"] = api["paths"]["/items"]["get"].clone();
    api["paths"]["/items"]["head"]["operationId"] = json!("itemsHead");
    let pulled = pulled(kind, &api.to_string()).await;
    let offer = Offer::new(&pulled);
    assert_eq!(offer.data("items")["responseMedia"], "application/json");
    assert_eq!(offer.operation("items")["output"], json!({"type":"object"}));
    assert!(offer.data("itemsHead").get("responseMedia").is_none());
    assert!(offer.operation("itemsHead").get("output").is_none());
    let binding = "items.api";
    let before = edit(
        &pulled.document,
        &[Edit::remove(&[
            "bindings",
            binding,
            "data",
            "responseMedia",
        ])],
    );
    let (report, _) = report(before).await;
    let row = entry(&report, binding);
    assert_eq!(row["status"], "stale");
    assert_eq!(row["change"], "dangerous");
    assert_eq!(row["proposal"]["data"]["responseMedia"], "application/json");
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("Pull proposes responseMedia \"application/json\" (OA31-105).")
    );
    for failure in [false, true] {
        let doc = if failure {
            edit(
                &pulled.document,
                &[Edit::set(
                    &["bindings", binding, "data", "failure"],
                    value(&json!(["404"])),
                )],
            )
        } else {
            pulled.document.clone()
        };
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(
            seen.clone(),
            reply(200, Some("application/x-ndjson"), "{}\n"),
        ));
        let (result, diagnostic) =
            sdk::diagnosed(&provider, BindingRequest::new(doc, binding), &["{}"]).await;
        assert_eq!(
            result.unwrap_err().code(),
            openbindings_openapi::CODE_RESPONSE
        );
        let sentence = diagnostic.unwrap().to_string();
        assert!(sentence.contains(r#"media type "application/x-ndjson" does not match the binding's responseMedia "application/json""#),"{sentence}");
        assert_eq!(
            seen.borrow()[0].header("accept"),
            Some(if failure {
                "application/json, application/problem+json"
            } else {
                "application/json"
            })
        );
    }
}

#[tokio::test]
async fn only_wildcards_elected_as_json_have_the_same_groupable_notice_on_pull_and_check() {
    let code = "openbindings.openapi.wildcard-response-json";
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let path = |range: &str, ty: &str| {
            json!({"get":{"responses":{"200":{"description":"ok",
            "content":{(range):{"schema":{"type":ty}}}}}}})
        };
        let api = json!({"openapi":version,"info":{"title":"Media","version":"1"},
            "paths":{"/a":path("*/*", "object"),"/b":path("application/*", "array"),
                     "/c":path("*/*", "string"),"/d":path("application/json", "object")}});
        let pulled = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&pulled);
        let (check, _) = report(pulled.document.clone()).await;
        for (key, range) in [
            ("get_a", Some("*/*")),
            ("get_b", Some("application/*")),
            ("get_c", None),
            ("get_d", None),
        ] {
            let current = entry(&check, &format!("{key}.api"));
            let expected = range.map(|r| format!(r#"Pull reads the only success media, "{r}", as application/json and names that in Accept."#));
            for (notes, field) in [
                (offer.loss_entries(key), "reasonCode"),
                (
                    current["notices"].as_array().map_or(&[][..], Vec::as_slice),
                    "code",
                ),
            ] {
                assert_eq!(
                    notes
                        .iter()
                        .filter(|n| n[field] == code)
                        .map(|n| n["message"].as_str().unwrap())
                        .collect::<Vec<_>>(),
                    expected.as_deref().into_iter().collect::<Vec<_>>()
                );
            }
        }
        let held = edit(
            &pulled.document,
            &[Edit::set(
                &["bindings", "get_a.api", "data", "responseMedia"],
                value(&json!("text/plain")),
            )],
        );
        let (check, _) = report(held).await;
        assert!(
            !entry(&check, "get_a.api")["notices"]
                .to_string()
                .contains(code)
        );
    }
}

#[tokio::test]
async fn springdoc_wildcards_elect_json_for_stations_and_leave_the_label_as_text() {
    let api = include_str!("fixtures/pull/springdoc-3.0.json");
    let pulled = pulled(KIND_30, api).await;
    let offer = Offer::new(&pulled);
    let station = json!({"$ref":"#/schemas/Station"});
    for (key, output) in [
        ("listStations", json!({"type":"array","items":station})),
        ("registerStation", station.clone()),
        ("getStation", station),
    ] {
        assert_eq!(offer.data(key)["responseMedia"], "application/json");
        assert_eq!(offer.operation(key)["output"], output);
        assert!(
            !offer
                .losses(key)
                .contains(&"openbindings.openapi.response-schema-not-projected".into())
        );
    }
    assert!(!satisfies(
        &pulled.document,
        "getStation",
        true,
        r#"{"id":null}"#
    ));
    assert!(offer.data("getLabel").get("responseMedia").is_none());
    assert_eq!(offer.operation("getLabel")["output"], json!({}));
    assert!(
        offer
            .losses("getLabel")
            .contains(&"openbindings.openapi.response-schema-not-projected".into())
    );
    let (_, label) = run(
        &pulled.document,
        "getLabel",
        r#"{"id":7}"#,
        None,
        reply(200, Some("text/plain"), "North"),
    )
    .await;
    assert_eq!(label, [r#""North""#]);
}

#[tokio::test]
async fn a_move_from_30_example_to_31_examples_keeps_the_binding_current() {
    let mut api = json!({"openapi":"3.0.3","info":{"title":"Stockroom","version":"1"},
    "paths":{"/item":{"get":{"operationId":"item","responses":{"200":{
        "description":"ok","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Item"}}}
    }}}}},"components":{"schemas":{"Item":{"type":"object","properties":{
        "id":{"type":"integer","example":4},
        "sample":{"example":{"a":1,"b":2},"examples":[{"b":2,"a":1.0}]},
        "label":{"examples":["one"],"example":"two"}
    }}}}});
    let first = pulled(KIND_30, &api.to_string()).await;
    let offer = Offer::new(&first);
    let members = &offer.schema("Item")["properties"];
    assert_eq!(members["id"], json!({"type":"integer","examples":[4]}));
    assert_eq!(members["sample"]["examples"].as_array().unwrap().len(), 1);
    assert_eq!(members["label"]["examples"], json!(["one", "two"]));
    api["openapi"] = json!("3.1.0");
    api["components"]["schemas"]["Item"]["properties"] = members.clone();
    let migrated = edit(
        &described(&first.document, &api),
        &[Edit::set(
            &["sources", sdk::SOURCE, "kind"],
            value(&json!(KIND_31)),
        )],
    );
    let (result, _) = report(migrated).await;
    assert_eq!(entry(&result, "item.api")["status"], "current");
    assert_eq!(entry(&result, "Item")["status"], "current");
}

#[tokio::test]
async fn a_huma_read_only_schema_link_can_be_echoed_in_a_31_request() {
    for (kind, version) in [(KIND_31, "3.1.0"), (KIND_30, "3.0.3")] {
        let media = json!({"application/json":{"schema":{"$ref":"#/components/schemas/Item"}}});
        let api = json!({"openapi":version,"info":{"title":"Huma","version":"1"},
            "servers":[{"url":"https://huma.example"}],
            "paths":{"/item":{"put":{"operationId":"putItem",
                "requestBody":{"required":true,"content":media},
                "responses":{"200":{"description":"ok","content":media}}}}},
            "components":{"schemas":{"Item":{"type":"object","additionalProperties":false,
                "properties":{"$schema":{"readOnly":true,"type":"string"},"id":{"type":"integer"}},
                "required":["id","$schema"]}}}});
        let first = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&first);
        let input = offer.schema("Item-Input");
        assert_eq!(input["required"], json!(["id"]));
        assert_eq!(
            input["properties"].get("$schema").is_some(),
            kind == KIND_31
        );
        let fetched = json!({"id":7,"$schema":"https://huma.example/schemas/Item.json"});
        assert!(satisfies(
            &first.document,
            "putItem",
            true,
            &fetched.to_string()
        ));
        let body = json!({"payload":fetched});
        assert_eq!(
            satisfies(&first.document, "putItem", false, &body.to_string()),
            kind == KIND_31
        );
        if kind == KIND_31 {
            assert_eq!(input["properties"]["$schema"]["readOnly"], true);
            let (wire, _) = run(
                &first.document,
                "putItem",
                &body.to_string(),
                None,
                reply(
                    200,
                    Some("application/json"),
                    r#"{"id":7,"$schema":"schema"}"#,
                ),
            )
            .await;
            assert_eq!(parse(wire.text().unwrap()), fetched);
        }
    }
}

#[tokio::test]
async fn forms_whose_schema_excludes_objects_are_reported_under_oa31_073() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let schema = json!({"$ref":"#/components/schemas/File"});
        let form = "application/x-www-form-urlencoded";
        let multipart = "multipart/form-data";
        let post = |required, content| {
            json!({"post":{"requestBody":{"required":required,"content":content},
            "responses":{"204":{"description":"empty"}}}})
        };
        let api = json!({"openapi":version,"info":{"title":"Uploads","version":"1"},
            "paths":{
                "/url":post(true,json!({form:{"schema":schema}})),
                "/file":post(true,json!({multipart:{"schema":schema}})),
                "/both":post(true,json!({form:{"schema":schema},multipart:{"schema":schema}})),
                "/choice":post(true,json!({form:{"schema":schema},"text/plain":{}})),
                "/optional":post(false,json!({multipart:{"schema":schema}})),
                "/unknown":post(true,json!({multipart:{"schema":{}}}))
            }, "components":{"schemas":{"File":{"type":"string","format":"binary"}}}});
        let first = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&first);
        let omissions = offer.result["report"]["omitted"].as_array().unwrap();
        assert_eq!(omissions.len(), 3, "{omissions:?}");
        for path in ["both", "file", "url"] {
            let target = format!("/paths/~1{path}/post");
            let row = omissions
                .iter()
                .find(|o| o["details"]["target"] == target)
                .unwrap();
            assert_eq!(row["status"], "excluded");
            assert_eq!(row["rule"], "OA31-073");
            assert_eq!(
                row["reasonCode"],
                "openbindings.openapi.form-body-non-object"
            );
            assert!(offer.operation(&format!("post_{path}")).is_null());
        }
        assert_eq!(offer.data("post_choice")["media"], "text/plain");
        assert!(offer.data("post_optional")["input"].get("body").is_none());
        assert!(
            offer
                .losses("post_optional")
                .contains(&"openbindings.openapi.request-body-not-sendable".into())
        );
        assert_eq!(offer.data("post_unknown")["input"]["body"], "payload");
    }
}

#[tokio::test]
async fn exact_and_range_success_media_take_precedence_over_default_in_both_kinds() {
    let json_default =
        json!({"description":"other","content":{"application/json":{"schema":{"type":"object"}}}});
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        for (status, media, selected, output) in [
            (
                "200",
                "application/pdf",
                "application/pdf",
                json!({"type":"string","contentEncoding":"base64"}),
            ),
            (
                "2XX",
                "image/png",
                "image/png",
                json!({"type":"string","contentEncoding":"base64"}),
            ),
            (
                "200",
                "application/json",
                "application/json",
                json!({"anyOf":[{"type":"string"},{"type":"object"}]}),
            ),
            ("204", "", "application/json", json!({"type":"object"})),
            ("", "", "application/json", json!({"type":"object"})),
        ] {
            let mut responses = json!({"default":json_default});
            if !status.is_empty() {
                responses[status] = json!({"description":"success"});
                if !media.is_empty() {
                    responses[status]["content"] = json!({(media):{"schema":{"type":"string"}}});
                }
            }
            let api = json!({"openapi":version,"info":{"title":"Media","version":"1"},
                "servers":[{"url":"https://example.test"}],
                "paths":{"/file":{"get":{"operationId":"file","responses":responses}}}});
            let pulled = pulled(kind, &api.to_string()).await;
            let offer = Offer::new(&pulled);
            assert_eq!(offer.data("file")["responseMedia"], selected);
            assert_eq!(offer.operation("file")["output"], output);
            if media == "application/pdf" {
                let (wire, values) = run(
                    &pulled.document,
                    "file",
                    "{}",
                    None,
                    reply(200, Some("application/pdf"), "%PDF"),
                )
                .await;
                assert_eq!(wire.header("accept"), Some(selected));
                assert_eq!(values, [r#""JVBERg==""#]);
                assert!(
                    !offer
                        .losses("file")
                        .iter()
                        .any(|loss| loss.ends_with("default-success-response"))
                );
            }
        }
    }
}

#[tokio::test]
async fn text_content_loss_explains_the_representation_without_presuming_a_source_error() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        for (schema, input) in [
            (json!({"type":"object"}), r#"{"p":{}}"#),
            (
                json!({"type":"array","items":{"type":"string"}}),
                r#"{"p":[]}"#,
            ),
        ] {
            let api = json!({"openapi":version,"info":{"title":"View","version":"1"},
              "servers":[{"url":"https://view.example.test"}],
              "paths":{"/read":{"parameters":[{"in":"query","name":"p","required":true,
                "content":{"text/plain":{"schema":schema}}}],
                "get":{"operationId":"view","responses":{"204":{"description":"empty"}}}}}});
            let result = pulled(kind, &api.to_string()).await;
            let offer = Offer::new(&result);
            let [loss] = offer.loss_entries("view") else {
                panic!("one loss expected")
            };
            let pointer = "/paths/~1read/parameters/0/content/text~1plain/schema";
            assert_eq!(
                loss["reasonCode"],
                "openbindings.openapi.schema-not-projected"
            );
            assert_eq!(
                loss["details"],
                json!({"remedy":{"kind":"description","target":pointer}})
            );
            let message = loss["message"].as_str().unwrap();
            assert!(message.contains(pointer));
            assert!(message.contains("excludes strings"));
            assert!(
                message.contains("Text parameters carry strings, numbers or booleans (OA31-063).")
            );
            assert!(message.ends_with("Check the service's text format. Revise the schema only if it misstates that format."));
            assert!(!message.contains("Correct the description"));
            assert_eq!(
                offer.operation("view")["input"]["properties"]["p"],
                json!({})
            );
            let seen = Seen::default();
            let provider =
                OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
            let request = BindingRequest::new(result.document, "view.api");
            let (out, why) = sdk::diagnosed(&provider, request, &[input]).await;
            assert_eq!(out.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            assert_eq!(
                sdk::openapi(&why).refusal().unwrap().code(),
                "parameter-value-unsendable"
            );
            assert!(seen.borrow().is_empty());
        }
    }
}

#[tokio::test]
async fn the_text_declaration_to_check_survives_a_shortened_pull_report() {
    let parameters: Vec<_> = (0..12).map(|i| {
        let name = format!("p{i:02}");
        if matches!(i, 2 | 10 | 11) {
            json!({"name":name,"in":"query","content":{"text/plain":{"schema":{"type":"object"}}}})
        } else {
            json!({"name":name,"in":"query","schema":{"type":"string"}})
        }
    }).collect();
    let api = json!({"openapi":"3.1.2","info":{"title":"View","version":"1"},
        "servers":[{"url":"https://view.example.test"}],
        "paths":{"/view":{"get":{"operationId":"view","parameters":parameters,
        "responses":{"204":{"description":"empty"}}}}}});
    let offer = Offer::new(&pulled(KIND_31, &api.to_string()).await);
    let [loss] = offer.loss_entries("view") else {
        panic!("one text loss expected")
    };
    assert_eq!(
        loss["reasonCode"],
        "openbindings.openapi.schema-not-projected"
    );
    let target = "/paths/~1view/get/parameters/2/content/text~1plain/schema";
    assert_eq!(
        loss["details"],
        json!({"remedy":{"kind":"description","target":target}})
    );
    let text = loss["message"].as_str().unwrap();
    assert_eq!(text.matches(target).count(), 1);
    assert_eq!(text.matches("/parameters/10/").count(), 1);
    assert!(!text.contains("/parameters/11/"));
    assert_eq!(text.matches("There is one more.").count(), 1);
    assert_eq!(text.matches("Check the service's text format.").count(), 1);
    assert!(!text.contains("Correct the description"));
}

#[tokio::test]
async fn inherited_text_target_remains_visible_beside_two_local_parameters() {
    let parameter = |name: &str| {
        json!({
            "name":name,"in":"query","content":{"text/plain":{"schema":{"type":"object"}}}
        })
    };
    let api = json!({"openapi":"3.1.2","info":{"title":"Read","version":"1"},
        "servers":[{"url":"https://view.example.test"}],
        "paths":{"/read":{"parameters":[parameter("p")],
            "get":{"operationId":"read","parameters":[parameter("q"),parameter("r")],
                "responses":{"204":{"description":"empty"}}}}}});
    let offer = Offer::new(&pulled(KIND_31, &api.to_string()).await);
    assert_eq!(
        offer.operation("read")["input"]["properties"],
        json!({"p":{},"q":{},"r":{}})
    );
    let [loss] = offer.loss_entries("read") else {
        panic!("one text loss expected")
    };
    assert_eq!(
        loss["reasonCode"],
        "openbindings.openapi.schema-not-projected"
    );
    let p = "/paths/~1read/parameters/0/content/text~1plain/schema";
    let q = "/paths/~1read/get/parameters/0/content/text~1plain/schema";
    let r = "/paths/~1read/get/parameters/1/content/text~1plain/schema";
    assert_eq!(
        loss["details"],
        json!({"remedy":{"kind":"description","target":p}})
    );
    let text = loss["message"].as_str().unwrap();
    assert_eq!(text.matches(p).count(), 1);
    assert_eq!(text.matches(q).count(), 1);
    assert!(!text.contains(r));
    assert_eq!(text.matches("There is one more.").count(), 1);
    assert_eq!(text.matches("Check the service's text format.").count(), 1);
    assert!(!text.contains("Correct the description"));
}

#[tokio::test]
async fn default_is_disclosed_separately_when_it_supplies_the_entire_output() {
    let default = json!({"description":"other","content":{"application/json":{
        "schema":{"$ref":"#/components/schemas/Error"}
    }}});
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let api = json!({"openapi":version,"info":{"title":"Notes","version":"1"},
        "components":{"schemas":{"Error":{"type":"object"}}},
        "paths":{
            "/json/notes/{id}":{"delete":{"operationId":"deleteNote","parameters":[
                {"in":"path","name":"id","required":true,"schema":{"type":"string"}}
            ],"responses":{"204":{"description":"gone"},"default":default}}},
            "/json/notes":{"get":{"operationId":"listNotes","responses":{
                "200":{"description":"list","content":{"application/json":{
                    "schema":{"type":"array","items":{"type":"string"}}
                }}},"default":default
            }}},
            "/also":{"get":{"operationId":"alsoEmpty","responses":{
                "201":{"description":"created","content":{}},"202":{"description":"accepted"},"default":default
            }}},
            "/reset":{"get":{"operationId":"reset","responses":{
                "204":default,"205":default,"201":{"description":"created"},"default":default
            }}},
            "/pdf":{"get":{"operationId":"getPdf","responses":{
                "200":{"description":"pdf","content":{"application/pdf":{}}},"default":default
            }}}
        }});
        let offer = Offer::new(&pulled(kind, &api.to_string()).await);
        let error = json!({"$ref":"#/schemas/Error"});
        assert_eq!(offer.operation("deleteNote")["output"], error);
        assert_eq!(
            offer.loss_entries("deleteNote"),
            [json!({
                "reasonCode":"openbindings.openapi.default-only-success-response",
                "message":"Status 204 declares no content, so the output comes only from the default response."
            })]
        );
        assert_eq!(
            offer.operation("listNotes")["output"],
            json!({"anyOf":[
                {"type":"array","items":{"type":"string"}}, error
            ]})
        );
        assert_eq!(
            offer.loss_entries("listNotes"),
            [json!({
                "reasonCode":"openbindings.openapi.default-success-response",
                "message":"The output includes the default response, which can describe an undeclared 2xx status."
            })]
        );
        assert_eq!(
            offer.loss_entries("alsoEmpty"),
            [json!({
                "reasonCode":"openbindings.openapi.default-only-success-response",
                "message":"Statuses 201, 202 declare no content, so the output comes only from the default response."
            })]
        );
        assert_eq!(offer.operation("reset")["output"], error);
        assert_eq!(
            offer.loss_entries("reset"),
            [json!({
                "reasonCode":"openbindings.openapi.default-only-success-response",
                "message":"No content is read for statuses 201, 204, 205, so the output comes only from the default response."
            })]
        );
        assert_eq!(offer.data("getPdf")["responseMedia"], "application/pdf");
        assert!(offer.loss_entries("getPdf").is_empty());
    }
}

#[tokio::test]
async fn a_deep_object_array_is_disclosed_and_an_object_keeps_its_slot() {
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.0")] {
        let api = json!({"openapi":version,"info":{"title":"Charges","version":"1"},
            "paths":{"/charges":{"get":{"operationId":"listCharges","parameters":[
                {"in":"query","name":"expand","style":"deepObject","explode":true,"schema":{"type":"array","items":{"type":"string"}}},
                {"in":"query","name":"discounts","style":"deepObject","explode":true,"schema":{"anyOf":[{"type":"array"},{"type":"string"}]}},
                {"in":"query","name":"filter","style":"deepObject","explode":true,"schema":{"anyOf":[{"type":"array"},{"type":"object"}]}}
            ],"responses":{"204":{"description":"empty"}}}}}});
        let offer = Offer::new(&pulled(kind, &api.to_string()).await);
        assert_eq!(
            offer.data("listCharges")["input"]["query"],
            json!({"expand":"expand","discounts":"discounts","filter":"filter"})
        );
        assert_eq!(
            offer.operation("listCharges")["input"]["properties"]["expand"],
            json!({"type":"array","items":{"type":"string"}})
        );
        assert_eq!(
            offer.data("listCharges")["arrayFormat"]["query"],
            json!({"expand":"brackets","discounts":"brackets","filter":"brackets"})
        );
        assert_eq!(
            offer.losses("listCharges"),
            ["openbindings.openapi.deep-object-reading"; 1]
                .into_iter()
                .chain(["openbindings.openapi.array-format-chosen"; 3])
                .collect::<Vec<_>>()
        );
        sdk::assert_refused(
            kind,
            &api,
            offer.data("listCharges"),
            &json!({"filter":{"a[":1}}),
            "parameter-value-unsendable",
        )
        .await;
    }
}

/// In 3.2 a declared shape without an object takes no `arrayFormat` entry and is left out of
/// the input, since a call could not send it (OA32-031).
#[tokio::test]
async fn openapi32_leaves_out_a_deep_object_that_admits_no_object() {
    let deep =
        |schema: Value| json!({"in":"query","style":"deepObject","explode":true,"schema":schema});
    let named = |name: &str, schema: Value| {
        let mut parameter = deep(schema);
        parameter["name"] = json!(name);
        parameter
    };
    let array = json!({"type":"array","items":{"type":"string"}});
    let api = json!({"openapi":"3.2.1","info":{"title":"Charges","version":"1"},"paths":{"/charges":{"post":{
        "operationId":"charge","parameters":[named("expand", array.clone()), named("size", json!({"type":"integer"})),
            named("filter", json!({"type":["object","string"]}))],
        "requestBody":{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{
            "tags":array,"count":{"type":"integer"},"sort":{"type":"object"},
            "rows":{"type":"array","items":{"type":"object"}}}},
            "encoding":{"tags":deep(json!({})),"count":deep(json!({})),"sort":deep(json!({})),"rows":deep(json!({}))}}}},
        "responses":{"204":{"description":"empty"}}}}}});
    let mut api = api;
    for (_, entry) in api["paths"]["/charges"]["post"]["requestBody"]["content"]
        ["application/x-www-form-urlencoded"]["encoding"]
        .as_object_mut()
        .unwrap()
    {
        entry.as_object_mut().unwrap().remove("in");
        entry.as_object_mut().unwrap().remove("schema");
    }
    let offer = Offer::new(&pulled(KIND_32, &api.to_string()).await);
    let data = offer.data("charge");
    assert_eq!(data["input"]["query"], json!({"filter":"filter"}));
    assert_eq!(
        data["arrayFormat"]["query"],
        json!({"filter":"brackets"}),
        "{data}"
    );
    let body = &offer.operation("charge")["input"]["properties"]["payload"]["properties"];
    assert_eq!(body.get("tags"), None);
    assert_eq!(body.get("count"), None);
    assert!(
        body.get("sort").is_some() && body.get("rows").is_some(),
        "{body}"
    );
}

#[tokio::test]
async fn an_untyped_form_body_takes_only_objects_and_keeps_its_properties() {
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.0")] {
        for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
            for schema in [json!({}), json!({"properties":{"name":{"type":"string"}}})] {
                let api = json!({"openapi":version,"info":{"title":"Forms","version":"1"},
                    "paths":{"/upload":{"post":{"operationId":"uploadAny","requestBody":{"required":true,"content":{(media):{"schema":schema}}},
                    "responses":{"204":{"description":"empty"}}}}}});
                let offer = Offer::new(&pulled(kind, &api.to_string()).await);
                let mut expected = schema;
                expected["type"] = json!("object");
                assert_eq!(
                    offer.operation("uploadAny")["input"]["properties"]["payload"],
                    expected
                );
            }
        }
    }
}

#[tokio::test]
async fn content_parameter_members_keep_json_and_text_schemas() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.0")] {
        let mut params = Vec::new();
        for (name, location, media, schema) in [
            ("data", "path", "application/json", json!({"type":"object"})),
            (
                "opts",
                "query",
                "application/json",
                json!({"type":"object","required":["n"]}),
            ),
            (
                "X-View",
                "header",
                "application/json",
                json!({"$ref":"#/components/schemas/View"}),
            ),
            (
                "edition",
                "cookie",
                "text/plain",
                json!({"type":"string","maxLength":3}),
            ),
            ("opaque", "query", "text/plain", json!({"type":"object"})),
            (
                "composed",
                "query",
                "text/plain",
                json!({"allOf":[{"anyOf":[{"type":"array","items":{"type":"string"}},{"$ref":"#/components/schemas/View"}]}]}),
            ),
            (
                "choice",
                "query",
                "text/plain",
                json!({"oneOf":[{"type":"string"},{"type":"integer"}]}),
            ),
        ] {
            params.push(json!({"in":location,"name":name,"required":location=="path","content":{(media):{"schema":schema}}}));
        }
        let api = json!({"openapi":version,"info":{"title":"View","version":"1"},
            "components":{"schemas":{"View":{"type":"object"}}},
            "paths":{"/view/{data}":{"get":{"operationId":"lookupView","parameters":params,"responses":{"204":{"description":"empty"}}}}}});
        let offer = Offer::new(&pulled(kind, &api.to_string()).await);
        assert_eq!(
            offer.operation("lookupView")["input"]["properties"],
            json!({
                "data":{"type":"object"},"opts":{"type":"object","required":["n"]},"X-View":{"$ref":"#/schemas/View"},
                "edition":{"type":"string","maxLength":3},"opaque":{},"composed":{},
                "choice":{"oneOf":[{"type":"string"},{"type":"integer"}]}
            })
        );
        assert!(
            offer.result["report"]["added"]
                .to_string()
                .contains("excludes strings")
        );
    }
}

#[tokio::test]
async fn the_stale_row_keeps_authored_annotations_and_reports_properties_named_like_them() {
    let mut api = parse(STORAGE);
    let sku = &mut api["components"]["schemas"]["Sku"];
    *sku = json!({"type":"object","properties":{"description":{"type":"string"}}});
    let document = adopted(KIND_31, &api.to_string()).await;
    let document = edit(
        &document,
        &[Edit::set(
            &["schemas", "Sku", "description"],
            value(&json!("Our stock item")),
        )],
    );
    api["components"]["schemas"]["Sku"]["properties"] = json!({"updatedAt":{"type":"string"}});
    let (result, _) = report(described(&document, &api)).await;
    let message = entry(&result, "Sku")["message"].as_str().unwrap();
    assert!(
        message.contains(r#"removes "/properties/description""#),
        "{message}"
    );
    assert!(
        message.contains(r#"adds "/properties/updatedAt""#),
        "{message}"
    );
    assert!(!message.contains(r#""/description""#), "{message}");
}

#[tokio::test]
async fn a_removed_nullable_keyword_is_named_as_no_schema_keyword() {
    let mut api = parse(STORAGE);
    api["components"]["schemas"]["Sku"] =
        json!({"type":"object","properties":{"isbn":{"type":"string"}}});
    let document = adopted(KIND_31, &api.to_string()).await;
    for (path, extra, keyword) in [
        (
            vec!["schemas", "Sku", "properties", "isbn", "nullable"],
            json!(true),
            true,
        ),
        (
            vec!["schemas", "Sku", "properties", "nullable"],
            json!({"type":"string"}),
            false,
        ),
    ] {
        let held = edit(&document, &[Edit::set(&path, value(&extra))]);
        let (result, _) = report(held).await;
        let message = entry(&result, "Sku")["message"].as_str().unwrap();
        assert!(message.contains("removes"), "{message}");
        assert_eq!(
            message.ends_with(r#""nullable" is not a JSON Schema keyword and has no effect here."#),
            keyword,
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_media_mismatch_uses_the_status_declaration_and_the_projected_outputs() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let declared = "application/vnd.stock+json";
        let content = |ty| {
            json!({"description":"ok","content":{
                "application/json":{"schema":{"type":"string"}},
                (declared):{"schema":{"type":ty}}
            }})
        };
        let get = |responses| json!({"get":{"responses":responses}});
        let api = json!({"openapi":version,"info":{"title":"Formats","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":{
            "/same":get(json!({"200":content("string")})),
            "/charset":get(json!({"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object"}},"text/plain; charset=utf-8":{"schema":{"type":"string"}}}}})),
            "/profile":get(json!({"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object"}},"text/html; charset=utf-8; profile=v1":{"schema":{"type":"string"}}}}})),
            "/separate":get(json!({"200":{"description":"one","content":{"application/json":{}}},
                "201":{"description":"another","content":{(declared):{}}}})),
            "/range":get(json!({"200":{"description":"empty"},"2XX":content("integer"),"default":{"description":"fallback","content":{"text/plain":{}}}})),
            "/fallback":get(json!({"200":content("string"),"default":{"description":"fallback","content":{"application/*+json; profile=v2":{"schema":{"type":"object"}}}}}))
        }});
        let pulled = pulled(kind, &api.to_string()).await;
        let undeclared = "The description does not declare this media type for this status (OA31-105). Correct the description at \"";
        let charset = "its charset is neither utf-8 nor us-ascii (OA31-121). Check the response charset with the service.";
        let (json, text, latin) = (
            "application/json",
            "text/plain; charset=utf-8",
            "text/plain; charset=iso-8859-1",
        );
        for (path, status, selected, received, next) in [
            ("same", 200, json, declared, Ok(declared)),
            ("separate", 201, json, declared, Ok(declared)),
            ("same", 200, json, "text/csv", Err(undeclared)),
            ("charset", 200, json, latin, Err(charset)),
            ("charset", 200, json, "text/plain", Ok("text/plain")),
            (
                "profile",
                200,
                json,
                "text/html; charset=utf-8; profile=v2",
                Ok("text/html; charset=utf-8"),
            ),
            ("range", 200, json, declared, Err(undeclared)),
            ("range", 201, json, declared, Ok(declared)),
            ("range", 201, json, "text/plain", Err(undeclared)),
            (
                "fallback",
                201,
                json,
                "application/vnd.stock+json; charset=utf-8; profile=v2",
                Ok("application/vnd.stock+json; profile=v2"),
            ),
            (
                "fallback",
                201,
                json,
                "application/vnd.stock+json; profile=v1",
                Ok(declared),
            ),
            ("charset", 200, text, latin, Err(charset)),
            ("charset", 200, text, "text/plain", Ok("text/plain")),
            // The binding's own type, at a status that does not declare it.
            ("separate", 201, "application/json; v=1", json, Ok(json)),
        ] {
            let binding = format!("get_{path}.api");
            let provider = OpenApi::default()
                .with_transport(host(Seen::default(), reply(status, Some(received), "42")));
            let call = async |selected: &str| {
                let held = edit(
                    &pulled.document,
                    &[Edit::set(
                        &["bindings", &binding, "data", "responseMedia"],
                        value(&json!(selected)),
                    )],
                );
                sdk::diagnosed(&provider, BindingRequest::new(held, &binding), &["{}"]).await
            };
            let (result, diagnostic) = call(selected).await;
            assert_eq!(
                result.unwrap_err().code(),
                openbindings_openapi::CODE_RESPONSE
            );
            let diagnostic = diagnostic.unwrap();
            assert_eq!(
                sdk::openapi(&diagnostic).response_reason().unwrap().code(),
                if next == Err(undeclared) {
                    "response-media-undeclared"
                } else {
                    "response-media-mismatch"
                }
            );
            let message = diagnostic.to_string();
            assert!(message.contains(received), "{message}");
            let ending = match next {
                Ok(accepted) => {
                    // The step works as printed.
                    assert!(call(accepted).await.0.is_ok(), "{path} {received}");
                    format!(
                        "(OA31-117). To accept this response, set responseMedia to {accepted:?}."
                    )
                }
                Err(why) if why == undeclared => format!("{why}/paths/~1{path}/get/responses\"."),
                Err(why) => why.to_owned(),
            };
            assert!(message.ends_with(&ending), "{message}");
        }
    }
}

#[tokio::test]
async fn a_single_json_success_refuses_html_and_proposes_the_selector_on_refresh() {
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.0")] {
        let api = json!({"openapi":version,"info":{"title":"Books","version":"1"},"servers":[{"url":"https://example.test"}],
            "paths":{"/books":{"get":{"operationId":"getBookHtml","responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object"}}}}}}}}});
        let pulled = pulled(kind, &api.to_string()).await;
        let key = "getBookHtml.api";
        let old = edit(
            &pulled.document,
            &[Edit::remove(&["bindings", key, "data", "responseMedia"])],
        );
        let (refresh, _) = report(old).await;
        assert_eq!(
            entry(&refresh, key)["proposal"]["data"]["responseMedia"],
            "application/json"
        );
        let seen = Seen::default();
        let host = OpenApi::default()
            .with_transport(host(seen.clone(), reply(200, Some("text/html"), "<html/>")));
        let (result, why) = sdk::diagnosed(
            &host,
            BindingRequest::new(pulled.document.clone(), key),
            &["{}"],
        )
        .await;
        assert_eq!(seen.borrow()[0].header("accept"), Some("application/json"));
        assert_eq!(
            result.unwrap_err().code(),
            openbindings_openapi::CODE_RESPONSE
        );
        let why = why.unwrap();
        assert_eq!(
            sdk::openapi(&why).response_reason().unwrap().code(),
            "response-media-undeclared"
        );
        let broken = OpenApi::default().with_transport(self::host(
            Seen::default(),
            reply(200, Some("application/json"), "{\n  \"é\": @\n}"),
        ));
        let (_, bad_json) =
            sdk::diagnosed(&broken, BindingRequest::new(pulled.document, key), &["{}"]).await;
        let bad_json = bad_json.unwrap();
        let diagnostic = sdk::openapi(&bad_json);
        assert_eq!(
            diagnostic.response_reason().unwrap().code(),
            "malformed-json"
        );
        assert_eq!(
            diagnostic.json_parse_position(),
            Some(openbindings_openapi::JsonParsePosition {
                line: 2,
                byte_column: 9
            })
        );
        assert!(bad_json.to_string().contains("line 2, byte column 9"));
        assert!(sdk::openapi(&why).json_parse_position().is_none());

        assert!(why.to_string().contains(r#"media type "text/html" does not match the binding's responseMedia "application/json""#));
    }
}

#[tokio::test]
async fn pull_keeps_a_broader_response_media_and_the_service_can_send_a_new_profile() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let full = "application/json; charset=utf-8; profile=v1";
        let shorter = "application/json; charset=utf-8";
        let received = "application/json; CHARSET=UTF-8; profile=v2";
        let api = json!({"openapi":version,"info":{"title":"Summary","version":"1"},
        "servers":[{"url":"https://example.test"}],
        "paths":{"/summary":{"get":{"operationId":"summary","responses":{"200":{
            "description":"ok","content":{(full):{"schema":{"type":"object"}}}
        }}}}}});
        let doc = pulled(kind, &api.to_string()).await;
        assert_eq!(Offer::new(&doc).data("summary")["responseMedia"], full);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(
            seen.clone(),
            reply(200, Some(received), r#"{"title":"Ada"}"#),
        ));
        let (result, why) = sdk::diagnosed(
            &provider,
            BindingRequest::new(doc.document.clone(), "summary.api"),
            &["{}"],
        )
        .await;
        assert_eq!(seen.borrow()[0].header("accept"), Some(full));
        assert_eq!(
            result.unwrap_err().code(),
            openbindings_openapi::CODE_RESPONSE
        );
        let message = why.unwrap().to_string();
        assert!(
            message.contains(received) && message.contains(full),
            "{message}"
        );
        assert!(
            message.ends_with(&format!("set responseMedia to {shorter:?}.")),
            "{message}"
        );
        for choice in [shorter, "application/json"] {
            let held = edit(
                &doc.document,
                &[Edit::set(
                    &["bindings", "summary.api", "data", "responseMedia"],
                    value(&json!(choice)),
                )],
            );
            let (result, _) = report(held.clone()).await;
            assert_eq!(
                entry(&result, "summary.api")["status"],
                "current",
                "{result}"
            );
            let (wire, values) = run(
                &held,
                "summary",
                "{}",
                None,
                reply(200, Some(received), r#"{"title":"Ada"}"#),
            )
            .await;
            assert_eq!(wire.header("accept"), Some(choice));
            assert_eq!(values, [r#"{"title":"Ada"}"#]);
        }
    }
}

#[tokio::test]
async fn broadening_a_profile_includes_each_success_schema_the_binding_accepts() {
    let api = json!({"openapi":"3.1.2","info":{"title":"Lookup","version":"1"},
    "paths":{"/lookup":{"get":{"operationId":"lookup","responses":{"200":{"description":"ok",
        "content":{
            "application/json; profile=a":{"schema":{"type":"integer"}},
            "application/json; profile=b":{"schema":{"type":"string"}},
            "text/plain":{}
        }}}}}}});
    let pulled = pulled(KIND_31, &api.to_string()).await;
    let offer = Offer::new(&pulled);
    assert_eq!(
        offer.data("lookup")["responseMedia"],
        "application/json; profile=a"
    );
    let held = edit(
        &pulled.document,
        &[Edit::set(
            &["bindings", "lookup.api", "data", "responseMedia"],
            value(&json!("application/json")),
        )],
    );
    let (result, _) = report(held).await;
    let row = entry(&result, "lookup.api");
    assert_eq!(row["status"], "stale", "{row}");
    assert_eq!(
        row["proposal"]["output"],
        json!({"anyOf":[{"type":"integer"},{"type":"string"}]})
    );
    assert!(row["proposal"].get("data").is_none());
}

#[tokio::test]
async fn an_unmatched_response_media_has_a_repair_and_a_refusal_notice() {
    let api = json!({"openapi":"3.1.2","info":{"title":"Books","version":"1"},"paths":{"/book":{"get":{"operationId":"book","responses":{"200":{"description":"ok","content":{"application/json; profile=v1":{}}}}}}}});
    let held = pulled(KIND_31, &api.to_string()).await;
    let held = edit(
        &held.document,
        &[Edit::set(
            &["bindings", "book.api", "data", "responseMedia"],
            value(&json!("application/json; profile=v2")),
        )],
    );
    let request = openbindings_invocation::BindingRequest::new(held.clone(), "book.api");
    let preflight = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
    let openbindings_openapi::Preflight::Refused(refusal) = preflight else {
        panic!("expected OA31-105 refusal");
    };
    assert_eq!(refusal.code(), "response-media-unmatched");
    assert_eq!(
        refusal.class(),
        Some(openbindings_openapi::RefusalClass::Unusable)
    );
    assert!(refusal.message().unwrap().contains("OA31-105"));
    let (refresh, _) = report(held).await;
    let row = entry(&refresh, "book.api");
    assert_eq!(row["status"], "stale", "{row}");
    assert_eq!(
        row["proposal"]["data"]["responseMedia"],
        "application/json; profile=v1"
    );
    assert_eq!(
        row["notices"][0]["code"],
        "openbindings.openapi.response-media-unmatched"
    );
}

#[tokio::test]
async fn a_success_response_losing_its_body_can_be_repaired() {
    let mut api = json!({"openapi":"3.1.2","info":{"title":"Books","version":"1"},"paths":{"/book":{"get":{"operationId":"book",
        "responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object"}}}}}}}}});
    let initial = pulled(KIND_31, &api.to_string()).await;
    api["paths"]["/book"]["get"]["responses"] = json!({"204":{"description":"empty"}});
    let mut obi: Value = serde_json_compat::from_str(&initial.text()).unwrap();
    obi["sources"][sdk::SOURCE]["data"]["document"] = api;
    let (result, _) = report(sdk::conformant(&obi.to_string())).await;
    let row = entry(&result, "book.api");
    assert_eq!(row["status"], "stale", "{row}");
    assert_eq!(row["change"], "breaking");
    assert_eq!(row["proposal"]["remove"], json!(["output"]));
    let data = &row["proposal"]["data"];
    assert!(data.is_object() && data.get("responseMedia").is_none());
    assert_eq!(
        row["notices"][0]["code"],
        "openbindings.openapi.response-media-unmatched"
    );
    let message = row["notices"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("OA31-105") && message.contains("for a 2xx response"),
        "{message}"
    );
    obi["bindings"]["book.api"]["data"] = data.clone();
    obi["operations"]["book"]
        .as_object_mut()
        .unwrap()
        .remove("output");
    let (repaired, _) = report(sdk::conformant(&obi.to_string())).await;
    let row = entry(&repaired, "book.api");
    assert_eq!(row["status"], "current");
    assert!(row.get("notices").is_none());
}

#[tokio::test]
async fn optional_deep_object_form_members_keep_their_declared_types() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let style = json!({"style":"deepObject","explode":true});
        let array = json!({"type":"array","items":{"type":"object"}});
        let api = json!({"openapi":version,"info":{"title":"Form","version":"1"},"paths":{"/cancel":{"post":{
            "operationId":"cancel","requestBody":{"content":{"application/x-www-form-urlencoded":{
                "schema":{"type":"object","properties":{"expand":array,"discounts":{"anyOf":[array,{"type":"string","enum":[""]}]},
                    "filter":{"oneOf":[array,{"type":"object"}]},"note":{"type":"string"}}},
                "encoding":{"expand":style,"discounts":style,"filter":style}}}},
            "responses":{"204":{"description":"ok"}}}}}});
        let held = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&held);
        let properties = &offer.operation("cancel")["input"]["properties"]["payload"]["properties"];
        assert_eq!(properties["expand"], array);
        assert_eq!(
            properties["discounts"],
            json!({"anyOf":[array,{"type":"string","enum":[""]}]})
        );
        assert!(properties.get("filter").is_some());
        assert!(satisfies(
            &held.document,
            "cancel",
            false,
            r#"{"payload":{"filter":{},"note":"ok"}}"#
        ));
        for body in [
            json!({"expand":[]}),
            json!({"discounts":[]}),
            json!({"discounts":""}),
        ] {
            assert!(satisfies(
                &held.document,
                "cancel",
                false,
                &json!({"payload":body}).to_string()
            ));
        }
        assert_eq!(
            offer.data("cancel")["arrayFormat"]["body"],
            json!({"expand":"brackets","discounts":"brackets","filter":"brackets"})
        );
        assert!(!satisfies(
            &held.document,
            "cancel",
            false,
            r#"{"payload":{"expand":42}}"#
        ));
    }
}

fn resolved_styled_form(kind: &str, version: &str, filter: Value) -> Value {
    let mut api = json!({"openapi":version,"info":{"title":"Form","version":"1"},
            "components":{"schemas":{"Tags":{"type":"array","items":{"type":"object"}},
                "Form":{"type":"object","required":["tags"],"properties":{
                    "tags":{"$ref":"#/components/schemas/Tags"},"filter":filter}}}},
            "paths":{"/form":{"post":{"operationId":"form","requestBody":{"required":true,
                "content":{"application/x-www-form-urlencoded":{"schema":{
                    "$ref":"#/components/schemas/Form","description":"Form body","required":["filter"]},
                    "encoding":{"tags":{"style":"form"},"filter":{"style":"deepObject","explode":true}}}}},
                "responses":{"204":{"description":"ok"}}}}}});
    // A 3.0 Reference Object ignores siblings. The property reference still
    // forces the form's wire view to be built in both editions.
    if kind == KIND_30 {
        api["components"]["schemas"]["Form"]["required"] = json!(["tags", "filter"]);
    }
    api
}

#[tokio::test]
async fn resolved_forms_keep_the_required_styled_members_of_each_schema() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let api = resolved_styled_form(
            kind,
            version,
            json!({"type":"object","properties":{"q":{"type":"string"}}}),
        );
        let held = pulled(kind, &api.to_string()).await;
        assert!(satisfies(
            &held.document,
            "form",
            false,
            r#"{"payload":{"tags":[],"filter":{"q":"x"}}}"#
        ));
        for missing in [
            r#"{"payload":{"tags":[]}}"#,
            r#"{"payload":{"filter":{"q":"x"}}}"#,
        ] {
            assert!(!satisfies(&held.document, "form", false, missing));
        }
    }
}

#[tokio::test]
async fn resolved_forms_offer_a_required_deep_object_string() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let api = resolved_styled_form(kind, version, json!({"type":"string"}));
        let held = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&held);
        assert_eq!(offer.data("form")["input"], json!({"body":"payload"}));
        assert!(satisfies(
            &held.document,
            "form",
            false,
            r#"{"payload":{"filter":"abc","tags":[{}]}}"#
        ));
        assert!(!satisfies(
            &held.document,
            "form",
            false,
            r#"{"payload":{"filter":42,"tags":[{}]}}"#
        ));
    }
}

#[tokio::test]
async fn required_styled_values_get_their_own_form_and_query_choices() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let schema = json!({"type":"object","required":["address"],"properties":{"address":{"type":"object"}}});
        let form = json!({"schema":{"type":"object","required":["billing"],"properties":{"billing":schema}},
            "encoding":{"billing":{"style":"deepObject","explode":true}}});
        let ok = json!({"204":{"description":"ok"}});
        let mut api = json!({"openapi":version,"info":{"title":"Style","version":"1"},"paths":{}});
        for (key, param) in [
            (
                "deep",
                json!({"name":"filter","in":"query","required":true,"style":"deepObject","explode":true,"schema":schema}),
            ),
            (
                "array",
                json!({"name":"timeline","in":"query","required":true,"schema":{"type":"array","items":{"type":"object"}}}),
            ),
        ] {
            api["paths"][format!("/{key}")]["get"] =
                json!({"operationId":key,"parameters":[param],"responses":ok});
        }
        for (key, required) in [
            ("blocked", true),
            ("optional", false),
            ("alternative", true),
        ] {
            let mut content = json!({"application/x-www-form-urlencoded":form});
            if key == "alternative" {
                content["text/plain"] = json!({"schema":{"type":"string"}});
            }
            api["paths"][format!("/{key}")]["post"] = json!({"operationId":key,"requestBody":{"required":required,"content":content},"responses":ok});
        }
        if kind == KIND_31 {
            api["paths"]["/array"]["get"]["parameters"][0]["schema"]["type"] =
                json!(["array", "null"]);
        }
        let held = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&held);
        let omitted = offer.result["report"]["omitted"].as_array().unwrap();
        assert!(omitted.is_empty(), "{omitted:?}");
        assert_eq!(
            offer.data("deep")["arrayFormat"],
            json!({"query":{"filter":"brackets"}})
        );
        assert_eq!(
            offer.data("array")["arrayFormat"],
            json!({"query":{"timeline":"brackets"}})
        );
        for name in ["blocked", "optional", "alternative"] {
            assert_eq!(offer.data(name)["input"], json!({"body":"payload"}));
            assert_eq!(
                offer.data(name)["arrayFormat"],
                json!({"body":{"billing":"brackets"}})
            );
        }
        assert_eq!(
            offer.data("alternative")["media"],
            "application/x-www-form-urlencoded"
        );
        assert!(!satisfies(
            &held.document,
            "blocked",
            false,
            r#"{"payload":{"billing":{}}}"#
        ));
        sdk::assert_refused(
            kind,
            &api,
            offer.data("deep"),
            &json!({"filter":{}}),
            "parameter-required-absent",
        )
        .await;
    }
}

#[tokio::test]
async fn local_reference_targets_take_the_protocol_kind_of_their_use_site() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let api = json!({"openapi":version,"info":{"title":"Museum","version":"1"},
            "parameters":{"q":{"name":"search","in":"query","schema":{"type":"integer"}},
                "id":{"in":"query","name":"id","type":"integer"}},
            "entries":{"page":{"$ref":"#/entries/page2"},"page2":{"get":{"operationId":"search",
                "parameters":[{"$ref":"#/parameters/q"}],"responses":{"200":{"$ref":"#/results/ok"}}}}},
            "results":{"ok":{"description":"ok","content":{"application/json":{"schema":{"type":"boolean"}}}}},
            "paths":{"/search":{"$ref":"#/entries/page"},"/broken":{"get":{"operationId":"broken","parameters":[{"$ref":"#/parameters/id"}],"responses":{"204":{"description":"ok"}}}}}});
        // Escaped number signs and percent-encoded pointers denote the same targets.
        let text = api.to_string().replace("#/", r"\u0023%2F");
        let held = pulled(kind, &text).await;
        let offer = Offer::new(&held);
        assert_eq!(
            offer.operation("search")["input"]["properties"]["search"]["type"],
            "integer"
        );
        assert_eq!(offer.operation("search")["output"]["type"], "boolean");
        assert!(
            offer.operation("broken")["input"]["properties"]
                .get("id")
                .is_none()
        );
        assert!(offer.data("broken")["input"]["query"].get("id").is_none());
        assert_eq!(
            offer.loss_entries("broken")[0]["details"],
            json!({"in":"query","name":"id","rule":"OA31-023","remedy":{"kind":"description","target":"/parameters/id"}})
        );
    }
}

#[tokio::test]
async fn a_local_parameter_reference_in_a_supplied_path_item_uses_its_own_document() {
    use dynamic_openapi_client::graph::ResourceInput;
    let uri = "https://example.test/paths.json";
    let external = json!({"openapi":"3.1.2","info":{"title":"External","version":"1"},
        "parameters":{"q":{"name":"external","in":"query","schema":{"type":"integer"}}},
        "paths":{"/lookup":{"get":{"operationId":"lookup","parameters":[{"$ref":"#/parameters/q"}],
            "responses":{"204":{"description":"ok"}}}}}});
    let api = json!({"openapi":"3.1.2","info":{"title":"Main","version":"1"},
        "paths":{"/lookup":{"$ref":format!("{uri}#/paths/~1lookup")}}});
    let mut options = openbindings_openapi::Options::default();
    options
        .resources
        .push(ResourceInput::at(uri, external.to_string().into_bytes()).unwrap());
    let provider = OpenApi::new(options).unwrap();
    let held = sdk::pull_new(&provider, KIND_31, &data(&api.to_string()))
        .await
        .ok()
        .unwrap();
    assert_eq!(
        Offer::new(&held).operation("lookup")["input"]["properties"]["external"]["type"],
        "integer"
    );
}

#[tokio::test]
async fn conflicting_layouts_keep_independent_parameters() {
    let api = json!({"openapi":"3.1.2","info":{"title":"Layout","version":"1"},
        "components":{"callbacks":{"one":{"$ref":"#/x-response/headers"}},
            "responses":{"one":{"$ref":"#/x-response"}}},
        "x-response":{"description":"ok","headers":{"h":{}}},
        "x-query":{"name":"q","in":"query","schema":{"type":"string"}},
        "paths":{"/good":{"get":{"operationId":"good","parameters":[{"$ref":"#/x-query"}],"responses":{"204":{"description":"ok"}}}},
            "/bad":{"get":{"operationId":"bad","parameters":[{"$ref":"#/paths/~1bad/get"}],"responses":{"204":{"description":"ok"}}}}}});
    let held = pulled(KIND_31, &api.to_string()).await;
    let offer = Offer::new(&held);
    assert_eq!(
        offer.operation("good")["input"]["properties"]["q"]["type"],
        "string"
    );
    assert_eq!(
        offer.result["report"]["omitted"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        offer.result["report"]["omitted"][0]["item"],
        "operations/bad"
    );
}

#[tokio::test]
async fn layout_passes_share_the_source_work_budget() {
    let api = json!({"openapi":"3.1.2","info":{"title":"Layout","version":"1"},
        "x-padding":".".repeat(8 * 1024),
        "x-parameters":{"a":{"$ref":"#/x-parameters/b"},"b":{"in":"query","name":"q","schema":{"type":"integer"}}},
        "paths":{"/lookup":{"get":{"operationId":"lookup","parameters":[{"$ref":"#/x-parameters/a"}],
            "responses":{"204":{"description":"ok"}}}},
            "/list":{"get":{"operationId":"list","responses":{"204":{"description":"ok"}}}}}});
    let text = api.to_string();
    for passes in [1, 2] {
        let mut options = openbindings_openapi::Options::default();
        options.result_bytes = text.len() * passes;
        let held = sdk::pull_new(&OpenApi::new(options).unwrap(), KIND_31, &data(&text))
            .await
            .ok()
            .unwrap();
        let offer = Offer::new(&held);
        assert!(offer.operation("list").is_object());
        assert_eq!(offer.operation("lookup").is_object(), passes == 2);
    }
}

#[tokio::test]
async fn a_full_layout_keeps_operations_with_admitted_targets() {
    let mut options = openbindings_openapi::Options::default();
    options.graph_limits.layout_roots = 1;
    let provider = OpenApi::new(options).unwrap();
    let mut api = json!({"openapi":"3.1.2","info":{"title":"Layout","version":"1"},"paths":{}});
    for name in ["a", "b", "independent"] {
        let op = &mut api["paths"][format!("/{name}")]["get"];
        *op = json!({"operationId":name,"responses":{"204":{"description":"ok"}}});
        if name != "independent" {
            op["parameters"] = json!([{"$ref":format!("#/x-params/{name}")}]);
            api["x-params"][name] = json!({"name":name,"in":"query","schema":{"type":"string"}});
        }
    }
    let held = sdk::pull_new(&provider, KIND_31, &data(&api.to_string()))
        .await
        .ok()
        .unwrap();
    let offer = Offer::new(&held);
    assert_eq!(
        offer.operation("a")["input"]["properties"]["a"]["type"],
        "string"
    );
    assert!(offer.operation("independent").is_object());
    // The layout had no room for `b`, which is this implementation's limit.
    let omitted = &offer.result["report"]["omitted"][0];
    assert_eq!(omitted["item"], "operations/b");
    assert_eq!(omitted["status"], "implementation-unsupported", "{omitted}");
    assert_eq!(omitted["details"]["class"], "notSupported", "{omitted}");
}

#[tokio::test]
async fn octet_form_members_keep_null_when_their_wire_types_admit_it() {
    for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
        for schema in [
            json!({}),
            json!(true),
            json!({"title":"Alt text"}),
            json!({"contentMediaType":"image/png"}),
            json!({"anyOf":[{"type":"string"},{"type":"null"}]}),
            json!({"oneOf":[{"type":"string"},{"type":"null"}]}),
        ] {
            let api = json!({"openapi":"3.1.2","info":{"title":"Upload","version":"1"},"servers":[{"url":"https://example.test"}],"paths":{"/upload":{"post":{"operationId":"upload",
                "requestBody":{"content":{(media):{"schema":{"type":"object","properties":{"alt":schema,"note":{"type":"string"}}},"encoding":{"alt":{"contentType":"application/octet-stream"}}}}},
                "responses":{"204":{"description":"ok"}}}}}});
            let held = pulled(KIND_31, &api.to_string()).await;
            let offer = Offer::new(&held);
            assert!(
                satisfies(
                    &held.document,
                    "upload",
                    false,
                    r#"{"payload":{"alt":null}}"#
                ),
                "{media} {schema}"
            );
            assert!(
                offer
                    .loss_entries("upload")
                    .iter()
                    .any(|n| n["reasonCode"] == "openbindings.openapi.form-member-octets"),
                "{media} {schema}"
            );
            // A null member contributes nothing to the form.
            let input = r#"{"payload":{"alt":null,"note":"kept"}}"#;
            let (wire, _) = run(&held.document, "upload", input, None, reply(204, None, "")).await;
            let body = String::from_utf8(wire.body.unwrap()).unwrap();
            assert!(body.contains("kept"), "{body}");
            for part in ["alt=", "name=\"alt\""] {
                assert!(!body.contains(part), "{body}");
            }
        }
    }
}

#[tokio::test]
async fn octet_form_members_respect_assertions_that_exclude_null() {
    for media in ["application/x-www-form-urlencoded", "multipart/form-data"] {
        let mut properties = json!({"m":{"const":"YQ=="},"e":{"enum":["YQ=="]},
            "list":{"$ref":"#/components/schemas/List"},"allowed":{"enum":["YQ==",null]}});
        if media == "application/x-www-form-urlencoded" {
            properties["nonNull"] = json!({"not":{"type":"null"}});
            properties["allowedByNot"] = json!({"not":{"type":"null","enum":["x"]}});
        }
        let encoding = properties
            .as_object()
            .unwrap()
            .keys()
            .map(|name| {
                (
                    name.clone(),
                    json!({"contentType":"application/octet-stream"}),
                )
            })
            .collect::<serde_json_compat::Map<_, _>>();
        let api = json!({"openapi":"3.1.2","info":{"title":"Upload","version":"1"},
            "servers":[{"url":"https://example.test"}],
            "components":{"schemas":{"List":{"anyOf":[{"type":"array","items":{"$ref":"#/components/schemas/Item"}},{"type":"null"}]},"Item":{"enum":["YQ=="]}}},
            "paths":{"/upload":{"post":{"operationId":"upload","requestBody":{"required":true,"content":{
                (media):{"schema":{"type":"object","required":["m"],"properties":properties},"encoding":encoding}}},
                "responses":{"204":{"description":"ok"}}}}}});
        let held = pulled(KIND_31, &api.to_string()).await;
        let valid = r#"{"payload":{"m":"YQ=="}}"#;
        assert!(satisfies(&held.document, "upload", false, valid));
        for payload in [
            json!({"m":null}),
            json!({"m":"YQ==","e":null}),
            json!({"m":"YQ==","list":[null]}),
        ] {
            assert!(
                !satisfies(
                    &held.document,
                    "upload",
                    false,
                    &json!({"payload":payload}).to_string()
                ),
                "{media} {payload}"
            );
        }
        assert!(satisfies(
            &held.document,
            "upload",
            false,
            r#"{"payload":{"m":"YQ==","allowed":null,"list":null}}"#
        ));
        if media == "application/x-www-form-urlencoded" {
            assert!(!satisfies(
                &held.document,
                "upload",
                false,
                r#"{"payload":{"m":"YQ==","nonNull":null}}"#
            ));
            assert!(satisfies(
                &held.document,
                "upload",
                false,
                r#"{"payload":{"m":"YQ==","allowedByNot":null}}"#
            ));
        }
        let (wire, _) = run(&held.document, "upload", valid, None, reply(204, None, "")).await;
        assert_eq!(wire.method, "POST");
        assert_eq!(wire.target, "https://example.test/upload");
        if media == "application/x-www-form-urlencoded" {
            assert_eq!(wire.text(), Some("m=YQ%3D%3D"));
        } else {
            assert!(wire.text().unwrap().contains("name=\"m\""));
            assert!(wire.text().unwrap().contains("\r\n\r\na\r\n"));
        }
    }
}

#[tokio::test]
async fn an_authored_success_media_projects_the_selected_output() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let api = json!({"openapi":version,"info":{"title":"Widget","version":"1"},"paths":{"/widget":{"get":{"operationId":"widget","responses":{"200":{"description":"ok","content":{
            "application/json":{"schema":{"type":"object"}},"text/plain":{"schema":{"type":"object"}}}}}}}}});
        let held = pulled(kind, &api.to_string()).await;
        let selected = edit(
            &held.document,
            &[Edit::set(
                &["bindings", "widget.api", "data", "responseMedia"],
                value(&json!("text/plain")),
            )],
        );
        let (checked, _) = report(selected.clone()).await;
        let row = entry(&checked, "widget.api");
        assert_eq!(row["proposal"]["output"], json!({"type":"string"}), "{row}");
        assert!(row["proposal"].get("data").is_none());
        let repaired = edit(
            &selected,
            &[Edit::set(
                &["operations", "widget", "output"],
                value(&row["proposal"]["output"]),
            )],
        );
        let (checked, _) = report(repaired).await;
        assert_eq!(entry(&checked, "widget.api")["status"], "current");
    }
}

#[tokio::test]
async fn json_cookie_disclosures_distinguish_empty_objects_and_nullable_values() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let mut api =
            json!({"openapi":version,"info":{"title":"Cookies","version":"1"},"paths":{}});
        let occupied =
            json!({"type":"object","required":["theme"],"properties":{"theme":{"type":"string"}}});
        let nullable = if kind == KIND_31 {
            json!({"anyOf":[occupied,{"type":"null"}]})
        } else {
            json!({"type":"string","nullable":true})
        };
        for (key, required, schema) in [
            ("blocked", true, occupied.clone()),
            ("optional", false, occupied),
            ("empty", true, json!({"type":"object"})),
            ("nullable", true, nullable),
            ("string", false, json!({"type":"string"})),
        ] {
            api["paths"][format!("/{key}")]["get"] = json!({"operationId":key,"parameters":[{"name":"prefs","in":"cookie","required":required,"content":{"application/json":{"schema":schema}}}],"responses":{"204":{"description":"ok"}}});
        }
        let held = pulled(kind, &api.to_string()).await;
        let offer = Offer::new(&held);
        let omitted = &offer.result["report"]["omitted"];
        assert_eq!(omitted.as_array().unwrap().len(), 1, "{omitted}");
        assert_eq!(omitted[0]["rule"], "OA31-072");
        for key in ["optional", "string"] {
            assert!(
                offer.operation(key)["input"]["properties"]
                    .get("prefs")
                    .is_none()
            );
            assert!(
                offer
                    .losses(key)
                    .contains(&"openbindings.openapi.parameter-not-sendable".into())
            );
        }
        assert!(satisfies(&held.document, "empty", false, r#"{"prefs":{}}"#));
        assert!(satisfies(
            &held.document,
            "nullable",
            false,
            r#"{"prefs":null}"#
        ));
    }
}

#[tokio::test]
async fn style_disclosures_follow_the_member_map_and_escape_pointer_tokens() {
    let object = json!({"type":["object","string"],"properties":{"t/~":{"type":"array","items":{"type":"string"}},"keep":{"type":"integer"}}});
    let style = json!({"style":"deepObject","explode":true});
    let api = json!({"openapi":"3.1.2","info":{"title":"Fields","version":"1"},"paths":{"/f":{"post":{"operationId":"f",
        "parameters":[{"in":"query","name":"v","style":"deepObject","explode":true,"schema":object}],
        "requestBody":{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"v":object,"omit":{"type":"string"}}},"encoding":{"v":style,"omit":style}}}},
        "responses":{"204":{"description":"ok"}}}}}});
    let held = pulled(KIND_31, &api.to_string()).await;
    let pointers = |notes: &[Value]| -> std::collections::BTreeSet<String> {
        notes
            .iter()
            .filter_map(|n| n["details"]["inputPointer"].as_str().map(str::to_owned))
            .collect()
    };
    let offer = Offer::new(&held);
    assert_eq!(
        pointers(offer.loss_entries("f")),
        ["/v"].map(str::to_owned).into()
    );
    for (map, expected) in [
        (json!({"body":"p/","query":{"v":"x~"}}), vec!["/x~0"]),
        (json!({"body":"*","query":{"v":"v"}}), vec!["/v"]),
        (json!({}), vec![]),
    ] {
        let changed = edit(
            &held.document,
            &[Edit::set(
                &["bindings", "f.api", "data", "input"],
                value(&map),
            )],
        );
        let (checked, _) = report(changed).await;
        let got = pointers(entry(&checked, "f.api")["notices"].as_array().unwrap());
        assert_eq!(
            got,
            expected.into_iter().map(str::to_owned).collect(),
            "{map}"
        );
    }
}

#[tokio::test]
async fn missing_references_relax_only_the_constraints_that_can_become_stricter() {
    let cases = [
        (
            "exclusive",
            json!({"type":"number","minimum":5,"oneOf":[{"$ref":"a.json"},{"$ref":"b.json"}],"anyOf":[{"maximum":9}]}),
            "7",
            "10",
        ),
        (
            "negated",
            json!({"type":"number","minimum":5,"not":{"$ref":"#/components/schemas/Incomplete"}}),
            "7",
            "4",
        ),
        (
            "conjunction",
            json!({"allOf":[{"$ref":"a.json"},{"type":"number","minimum":5}]}),
            "7",
            "4",
        ),
        (
            "conditional",
            json!({"type":"number","minimum":5,"if":{"$ref":"a.json"},"then":{"maximum":6},"else":{"maximum":9}}),
            "7",
            "10",
        ),
        (
            "contains",
            json!({"type":"array","minItems":2,"contains":{"allOf":[{"$ref":"a.json"},{"type":"number"}]},"minContains":1,"maxContains":1}),
            "[7,8]",
            "[7]",
        ),
        (
            "unevaluatedAllOf",
            json!({"type":"object","minProperties":1,"allOf":[{"$ref":"a.json"}],"unevaluatedProperties":false}),
            r#"{"x":1}"#,
            "{}",
        ),
        (
            "unevaluatedRefSibling",
            json!({"$ref":"a.json","type":"object","unevaluatedProperties":false}),
            r#"{"x":1}"#,
            "5",
        ),
        (
            "unevaluatedItems",
            json!({"type":"array","minItems":1,"oneOf":[{"$ref":"a.json"},{"type":"null"}],"unevaluatedItems":false}),
            "[1]",
            "[]",
        ),
        (
            "unevaluatedLocal",
            json!({"type":"object","anyOf":[{"$ref":"#/components/schemas/IncompleteObject"}],"unevaluatedProperties":false}),
            r#"{"x":1}"#,
            "5",
        ),
        (
            "unevaluatedThen",
            json!({"type":"object","if":{"type":"object"},"then":{"$ref":"a.json"},"unevaluatedProperties":false}),
            r#"{"x":1}"#,
            "5",
        ),
        (
            "unevaluatedElse",
            json!({"type":"object","if":false,"else":{"$ref":"a.json"},"unevaluatedProperties":false}),
            r#"{"x":1}"#,
            "5",
        ),
        (
            "unevaluatedDependent",
            json!({"type":"object","properties":{"x":{}},"dependentSchemas":{"x":{"$ref":"a.json"}},"unevaluatedProperties":false}),
            r#"{"x":1,"y":2}"#,
            "5",
        ),
        (
            "unevaluatedIndependent",
            json!({"type":"object","allOf":[{"properties":{"x":{"$ref":"a.json"}}}],"unevaluatedProperties":false}),
            r#"{"x":1}"#,
            r#"{"y":2}"#,
        ),
        (
            "exclusiveKnownOverlap",
            json!({"oneOf":[{"type":"number"},{"minimum":0},{"type":"boolean"},{"$ref":"a.json"}]}),
            "-1",
            "5",
        ),
        (
            "negatedDisjunction",
            json!({"not":{"anyOf":[{"$ref":"a.json"},{"type":"string"}]}}),
            "5",
            r#""s""#,
        ),
        (
            "additionalPropertiesIndependent",
            json!({"type":"object","properties":{"x":{}},"allOf":[{"$ref":"a.json"}],"additionalProperties":false}),
            r#"{"x":1}"#,
            r#"{"y":2}"#,
        ),
        (
            "itemsIndependent",
            json!({"type":"array","prefixItems":[{"$ref":"a.json"}],"items":false}),
            "[1]",
            "[1,2]",
        ),
    ];
    let components = json!({
        "Incomplete":{"allOf":[{"$ref":"a.json"},{"type":"number"}]},
        "IncompleteObject":{"allOf":[{"$ref":"a.json"}]}
    });
    for loss in relaxed(KIND_31, &components, &cases).await {
        assert_eq!(
            loss["reasonCode"],
            "openbindings.openapi.referenced-resource-missing"
        );
        assert!(loss.to_string().contains("a.json"), "{loss}");
        assert!(loss.to_string().contains("/$ref"), "{loss}");
    }
}

/// Pull an operation for each case's schema. What pull writes for it must accept the first
/// value, which the source accepts, and still reject the second. Returns what each operation
/// says it leaves out.
async fn relaxed(
    kind: &str,
    components: &Value,
    cases: &[(&str, Value, &str, &str)],
) -> Vec<Value> {
    let paths: serde_json_compat::Map<String, Value> = cases
        .iter()
        .map(|(name, schema, ..)| {
            (
                format!("/{name}"),
                json!({"post":{"operationId":name,
                    "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                    "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}),
            )
        })
        .collect();
    let version = if kind == KIND_30 { "3.0.4" } else { "3.1.2" };
    let description = json!({"openapi":version,"info":{"title":"Partial","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":paths,
        "components":{"schemas":components}});
    let pulled = sdk::pull_new(
        &OpenApi::default(),
        kind,
        &sdk::source_data(&description, Some("https://example.test/openapi.json")),
    )
    .await
    .ok()
    .unwrap();
    let offer = Offer::new(&pulled);
    let written = offer.result["additions"].to_string();
    for key in offer.schema_keys() {
        let reference = format!(r##""#/schemas/{key}""##);
        assert!(written.contains(&reference), "nothing needs {key}");
    }
    let mut losses = Vec::new();
    for (name, _, accepted, rejected) in cases {
        for output in [true, false] {
            let value = |value: &str| match output {
                true => value.to_owned(),
                false => format!(r#"{{"payload":{value}}}"#),
            };
            assert!(
                satisfies(&pulled.document, name, output, &value(accepted)),
                "{name} {output} rejects {accepted}"
            );
            assert!(
                !satisfies(&pulled.document, name, output, &value(rejected)),
                "{name} {output} accepts {rejected}"
            );
        }
        let loss = offer.loss_entries(name).iter().find(|entry| {
            let code = entry["reasonCode"].as_str().unwrap();
            code.ends_with(".schema-not-projected")
                || code.ends_with(".referenced-resource-missing")
        });
        losses.push(
            loss.unwrap_or_else(|| panic!("{name} says nothing"))
                .clone(),
        );
    }
    losses
}

#[tokio::test]
async fn a_keyword_left_out_never_makes_a_schema_stricter() {
    // No pattern pull writes can say the first in OpenAPI 3.0. The second is no pattern.
    for (kind, pattern) in [(KIND_30, r"[^\s]"), (KIND_31, "[")] {
        let text = json!({"type":"string","pattern":pattern});
        let components =
            json!({"Text":text,"Nested":{"allOf":[{"$ref":"#/components/schemas/Text"}]}});
        let nested = json!({"$ref":"#/components/schemas/Nested"});
        let mut cases = vec![
            (
                "negated",
                json!({"type":"string","not":text}),
                r#"" ""#,
                "5",
            ),
            (
                "negatedReference",
                json!({"type":"string","not":nested}),
                r#"" ""#,
                "5",
            ),
            (
                "negatedTwice",
                json!({"type":"string","not":{"not":text}}),
                r#""a""#,
                "5",
            ),
            (
                "negatedDeeper",
                json!({"type":"object","not":{"properties":{"a":text},"required":["a"]}}),
                r#"{"a":" "}"#,
                "5",
            ),
            (
                "negatedDisjunction",
                json!({"not":{"anyOf":[text,{"type":"boolean"}]}}),
                r#"" ""#,
                "true",
            ),
            (
                "exclusive",
                json!({"type":"string","maxLength":2,"oneOf":[text,{"maxLength":1}]}),
                r#"" ""#,
                r#""abc""#,
            ),
            (
                "exclusiveReference",
                json!({"type":"string","maxLength":2,"oneOf":[nested,{"maxLength":1}]}),
                r#"" ""#,
                r#""abc""#,
            ),
            (
                "badMember",
                json!({"type":"object","properties":{"id":17},"required":["id"],"additionalProperties":false}),
                r#"{"id":1}"#,
                r#"{"id":1,"x":2}"#,
            ),
            (
                "badProperties",
                json!({"type":"object","properties":17,"additionalProperties":false}),
                r#"{"x":1}"#,
                "5",
            ),
            (
                "badConjunct",
                json!({"allOf":[{"type":"string"},17]}),
                r#""a""#,
                "5",
            ),
            (
                "badBranch",
                json!({"type":"string","oneOf":[{"type":"string"},17]}),
                r#""a""#,
                "5",
            ),
            (
                "badNegation",
                json!({"type":"string","not":17}),
                r#""a""#,
                "5",
            ),
            (
                "badNegatedKeyword",
                json!({"type":"string","not":{"minLength":"3"}}),
                r#""a""#,
                "5",
            ),
        ];
        if kind == KIND_30 {
            cases.push((
                "badNullable",
                json!({"type":"string","nullable":"true","minLength":2}),
                "null",
                r#""a""#,
            ));
        } else {
            cases.extend([
                (
                    "negatedDependencies",
                    json!({"type":"object","not":{"dependencies":{"a":["b"]}}}),
                    r#"{"a":1}"#,
                    "5",
                ),
                (
                    "conditional",
                    json!({"type":"string","if":text,"then":{"maxLength":1},"else":{"maxLength":3}}),
                    r#""   ""#,
                    r#""    ""#,
                ),
                (
                    "badCondition",
                    json!({"type":"string","if":17,"then":{"maxLength":1},"else":{"maxLength":3}}),
                    r#""abc""#,
                    r#""abcd""#,
                ),
                (
                    "contains",
                    json!({"type":"array","contains":text,"maxContains":1}),
                    r#"["a"," "]"#,
                    "[]",
                ),
                (
                    "badMinContains",
                    json!({"type":"array","contains":{"type":"integer"},"minContains":"0"}),
                    "[]",
                    "5",
                ),
                (
                    "badPatternProperty",
                    json!({"type":"object","patternProperties":{"[":{}},"additionalProperties":false}),
                    r#"{"x":1}"#,
                    "5",
                ),
                (
                    "badPatternUnevaluated",
                    json!({"type":"object","allOf":[{"patternProperties":{"[":{}}}],"unevaluatedProperties":false}),
                    r#"{"x":1}"#,
                    "5",
                ),
                (
                    "badPropertiesUnevaluated",
                    json!({"type":"object","anyOf":[{"properties":17}],"unevaluatedProperties":false}),
                    r#"{"x":1}"#,
                    "5",
                ),
                (
                    "badConjunctUnevaluated",
                    json!({"type":"object","allOf":[17],"unevaluatedProperties":false}),
                    r#"{"x":1}"#,
                    "5",
                ),
                (
                    "badPrefixItem",
                    json!({"type":"array","prefixItems":[{},17],"items":false}),
                    "[1,2]",
                    "[1,2,3]",
                ),
                (
                    "badPrefixItems",
                    json!({"type":"array","prefixItems":17,"items":false}),
                    "[1]",
                    "5",
                ),
                (
                    "badPrefixItemsUnevaluated",
                    json!({"type":"array","prefixItems":[],"unevaluatedItems":false}),
                    "[1]",
                    "5",
                ),
                (
                    // A value left unchecked is still evaluated.
                    "unevaluatedIndependent",
                    json!({"type":"object","allOf":[{"properties":{"x":text}}],"unevaluatedProperties":false}),
                    r#"{"x":" "}"#,
                    r#"{"y":2}"#,
                ),
            ]);
        }
        for loss in relaxed(kind, &components, &cases).await {
            assert_eq!(
                loss["reasonCode"],
                "openbindings.openapi.schema-not-projected"
            );
        }
    }
}

#[tokio::test]
async fn a_choice_of_one_stays_as_written_when_its_branch_leaves_a_keyword_out() {
    let description = json!({"openapi":"3.1.2","info":{"title":"Choice","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/read":{"get":{"operationId":"read",
            "responses":{"200":{"description":"ok","content":{"application/json":{
                "schema":{"oneOf":[{"$ref":"#/components/schemas/Text"}]}}}}}}}},
        "components":{"schemas":{"Text":{"type":"string","pattern":"["}}}});
    let pulled = pulled(KIND_31, &description.to_string()).await;
    assert_eq!(
        Offer::new(&pulled).operation("read")["output"],
        json!({"oneOf":[{"$ref":"#/schemas/Text"}]})
    );
}

#[tokio::test]
async fn a_required_multipart_body_can_send_an_independent_part_without_a_media_choice() {
    let operation = |properties, required| {
        json!({"post":{"operationId":"upload",
        "requestBody":{"required":true,"content":{"multipart/form-data":{
            "schema":{"type":"object","properties":properties,"required":required},
            "encoding":{"avatar":{"contentType":"image/*"}}
        }}},"responses":{"204":{"description":"ok"}}}})
    };
    let mut description = json!({"openapi":"3.1.2","info":{"title":"Forms","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/upload":operation(
            json!({"avatar":{"type":"string"},"alt":{"type":"string"}}), json!([]))}});
    let first = pulled(KIND_31, &description.to_string()).await;
    let offer = Offer::new(&first);
    assert_eq!(offer.data("upload")["input"]["body"], "payload");
    assert!(
        !offer.loss_entries("upload").iter().any(|note| {
            note["details"]["inputPointer"] == "/payload/avatar"
                && note["message"].as_str().unwrap().contains("partMedia")
        }),
        "{}",
        offer.result
    );
    let (wire, _) = run(
        &first.document,
        "upload",
        r#"{"payload":{"alt":"portrait"}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert!(wire.text().unwrap().contains("portrait"));
    let request = BindingRequest::new(first.document, "upload.api");
    use sdk::{Call, TestCall};
    let input = JsonValue::parse(r#"{"payload":{"avatar":"eA=="}}"#).unwrap();
    let Call::Refused(refusal) = OpenApi::default()
        .call_result(&request, Some(&input))
        .await
        .unwrap()
    else {
        panic!("the range-only part needs a choice");
    };
    let message = refusal.message().unwrap();
    assert!(
        message.contains("/payload/avatar") && message.contains("partMedia"),
        "{message}"
    );

    for (properties, required) in [
        (json!({"avatar":{"type":"string"}}), json!([])),
        (
            json!({"avatar":{"type":"string"},"alt":{"type":"string"}}),
            json!(["avatar"]),
        ),
    ] {
        description["paths"]["/upload"] = operation(properties, required);
        let refused = pulled(KIND_31, &description.to_string()).await;
        assert_eq!(
            Offer::new(&refused).result["report"]["omitted"][0]["rule"],
            "OA31-078"
        );
    }
}

#[tokio::test]
async fn an_optional_range_only_part_does_not_hide_another_parts_refusal() {
    for (name, media, cause) in [
        (
            "doc",
            "text/plain; charset=koi8-r",
            "charset other than utf-8 or us-ascii (OA31-074)",
        ),
        ("café", "text/plain", "OA31-082"),
    ] {
        for with_avatar in [false, true] {
            let mut form = json!({
                "schema":{"type":"object", "properties":{}, "required":[name]},
                "encoding":{}
            });
            form["schema"]["properties"][name] = json!({"type":"string"});
            form["encoding"][name] = json!({"contentType":media});
            if with_avatar {
                form["schema"]["properties"]["avatar"] = json!({"type":"string"});
                form["encoding"]["avatar"] = json!({"contentType":"image/*"});
            }
            let api = json!({"openapi":"3.1.2","info":{"title":"Forms","version":"1"},
                "servers":[{"url":"https://example.test"}],
                "paths":{"/upload":{"post":{"operationId":"upload",
                    "requestBody":{"required":true,"content":{"multipart/form-data":form}},
                    "responses":{"204":{"description":"ok"}}}}}});
            let result = pulled(KIND_31, &api.to_string()).await;
            let offer = Offer::new(&result);
            let entry = &offer.result["report"]["omitted"][0];
            assert_eq!(entry["status"], "implementation-unsupported", "{entry}");
            assert_eq!(
                entry["reasonCode"],
                "openbindings.openapi.form-body-unimplemented"
            );
            assert!(
                entry["details"].get("partMediaRequired").is_none(),
                "{entry}"
            );
            let message = entry["message"].as_str().unwrap();
            assert!(message.contains(name) && message.contains(cause), "{entry}");
            assert!(!message.contains("avatar"), "{entry}");
        }
    }
}

#[tokio::test]
async fn refresh_preserves_each_authored_wire_choice_across_editions() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let form = json!({"schema":{"type":"object","properties":{"v":{"type":"string"}}},"encoding":{"v":{"contentType":"text/plain, application/json"}}});
        let api = json!({"openapi":version,"info":{"title":"Choices","version":"1"},"paths":{"/fields":{"post":{
            "operationId":"fields","parameters":[{"in":"query","name":"page","style":"deepObject","schema":{"type":"object","properties":{"sort":{"type":"array","items":{"type":"string"}}}}},{"in":"query","name":"free","schema":{}}],
            "requestBody":{"content":{"application/x-www-form-urlencoded":form,"multipart/form-data":form}},
            "responses":{"200":{"description":"ok","content":{"image/png":{},"application/json":{"schema":{"type":"object"}}}}}
        }}}});
        let fresh = adopted(kind, &api.to_string()).await;
        for changed in [false, true] {
            let mut held: Value = parse(&fresh.value().text());
            if changed {
                let mut revised = api.clone();
                revised["paths"]["/other"] = json!({"get":{"operationId":"other","responses":{"204":{"description":"empty"}}}});
                held["sources"]["api"]["data"]["document"] = json!(revised.to_string());
            }
            for (i, format) in ["indices", "repeat", "comma", "brackets"]
                .into_iter()
                .enumerate()
            {
                let k = format!("choice{i}.api");
                let mut binding = held["bindings"]["fields.api"].clone();
                let data = &mut binding["data"];
                data["media"] = json!(if i < 2 {
                    "application/x-www-form-urlencoded"
                } else {
                    "multipart/form-data"
                });
                data["partMedia"] =
                    json!({"v": if i%2==0 {"application/json"} else {"text/plain"}});
                assert_eq!(data["responseMedia"], "application/json");
                data["arrayFormat"] = json!({"query":{"page":format}});
                if i % 2 == 1 {
                    data["arrayFormat"]["query"]["free"] = json!("indices");
                }
                held["bindings"][k] = binding;
            }
            let (results, _) = report(sdk::conformant(&held.to_string())).await;
            for i in 0..4 {
                let row = entry(&results, &format!("choice{i}.api"));
                assert_eq!(row["status"], "current", "{kind} {changed} {row}");
                assert!(row.get("proposal").is_none(), "{row}");
            }
        }
    }
}

#[tokio::test]
async fn unreadable_optional_body_never_removes_the_saved_slot_or_input_contract() {
    let mut api = json!({"openapi":"3.1.2","info":{"title":"Upload","version":"1"},"paths":{"/form":{"post":{"operationId":"upload","requestBody":{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"token":{"type":"string"}}}}}},"responses":{"204":{"description":"empty"}}}}}});
    let held = adopted(KIND_31, &api.to_string()).await;
    let original = parse(&held.value().text());
    assert_eq!(
        original["bindings"]["upload.api"]["data"]["input"]["body"],
        "payload"
    );
    api["paths"]["/form"]["post"]["requestBody"]["content"] =
        json!({"multipart/mixed":{"schema":{"type":"object"}}});
    let (result, after) = report(described(&held, &api)).await;
    let row = entry(&result, "upload.api");
    assert_eq!(row["status"], "unassessed", "{row}");
    assert!(row.get("proposal").is_none(), "{row}");
    let applied = parse(&after.document.value().text());
    assert_eq!(applied["bindings"], original["bindings"]);
    assert_eq!(applied["operations"], original["operations"]);
}

#[tokio::test]
async fn additional_operations_preserve_case_and_disclose_each_rejected_key() {
    let op = |id| json!({"operationId":id,"responses":{"204":{"description":"done"}}});
    let api = json!({"openapi":"3.2.1","info":{"title":"Methods","version":"1"},
    "servers":[{"url":"https://example.test"}],"paths":{"/method":{"get":op("fixed"),"additionalOperations":{
      "GET":op("reserved"),"GO NOW":op("invalid"),"CONNECT":op("tunnel"),"get":op("lower"),"Manage":op("mixed")
    }}}});
    let first = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&first);
    assert_eq!(offer.data("fixed")["method"], "get");
    for (id, token) in [("lower", "get"), ("mixed", "Manage")] {
        assert_eq!(offer.data(id)["additionalMethod"], token);
        assert!(offer.data(id).get("method").is_none());
        let (wire, _) = run(&first.document, id, "{}", None, reply(204, None, "")).await;
        assert_eq!(wire.method, token);
    }
    for (key, code, class) in [
        ("GET", "additional-method-reserved", "invalid"),
        ("GO NOW", "additional-method-malformed", "invalid"),
        ("CONNECT", "additional-method-excluded", "excluded"),
    ] {
        let target = format!("/paths/~1method/additionalOperations/{key}");
        let rows: Vec<_> = offer.result["report"]["omitted"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["details"]["target"] == target)
            .collect();
        assert_eq!(rows.len(), 1, "{}", offer.result);
        assert_eq!(
            rows[0]["reasonCode"],
            format!("openbindings.openapi.{code}")
        );
        assert_eq!(rows[0]["status"], class);
    }
}

#[tokio::test]
async fn refresh_keeps_held_parameter_output_and_named_schema_when_constraints_are_unreadable() {
    let string = json!({"type":"string","minLength":7});
    let api = json!({"openapi":"3.1.2","info":{"title":"Contracts","version":"1"},
    "components":{"schemas":{"Record":string}},"paths":{"/records":{"get":{
        "operationId":"records","parameters":[{"in":"query","name":"id","schema":string}],
        "responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Record"}}}}}
    }}}});
    let saved = adopted(KIND_31, &api.to_string()).await;
    let original = parse(&saved.value().text());
    let sites = [
        ("records.api", "/paths/~1records/get/parameters/0/schema"),
        (
            "records.api",
            "/paths/~1records/get/responses/200/content/application~1json/schema",
        ),
        ("Record", "/components/schemas/Record"),
    ];
    for (key, site) in sites {
        for (unreadable, at) in [
            (
                json!({"$ref":"https://example.test/unavailable.json"}),
                "/$ref",
            ),
            (
                json!({"type":"object","properties":{"id":17},"required":["id"],"additionalProperties":false}),
                "/properties/id",
            ),
            (json!({"type":"object","properties":17}), "/properties"),
            (json!({"allOf":[{"type":"string"},17]}), "/allOf/1"),
            (json!({"not":{"items":[]}}), "/not/items"),
            (json!({"type":"string","minLength":"7"}), "/minLength"),
        ] {
            let mut revised = api.clone();
            *revised.pointer_mut(site).unwrap() = unreadable;
            let (result, after) = report(described(&saved, &revised)).await;
            let rows = result["report"]["existing"].as_array().unwrap();
            let row = rows
                .iter()
                .find(|r| r["binding"] == key || r["schema"] == key);
            let row = row.unwrap_or_else(|| panic!("{site}{at}: {rows:?}"));
            assert_eq!(row["status"], "unassessed", "{site}{at}: {row}");
            let said = |part: &Value| part.to_string().contains(&format!("{site}{at}"));
            assert!(said(&row["message"]) || said(&row["notices"]), "{row}");
            let updated = parse(&after.document.value().text());
            for key in ["bindings", "operations", "schemas"] {
                assert_eq!(updated[key], original[key], "{site}{at} {key}: {rows:?}");
            }
        }
    }
}

#[tokio::test]
async fn query_requires_a_declared_body_representation_before_any_binding_or_context_choice() {
    use openbindings_openapi::{Preflight, RefusalClass};
    use sdk::{Call, TestCall};
    let provider = OpenApi::default();
    let mut api = json!({"openapi":"3.2.1","info":{"title":"Lookup","version":"1"},
        "paths":{"/q":{"query":{"operationId":"find","requestBody":{"content":{"text/plain":{}}},
            "responses":{"204":{"description":"empty"}}}}}});
    let held = adopted(KIND_32, &api.to_string()).await;
    let key = "query-request-body-excluded";
    let message = "QUERY needs a request body in a media type the kind can send (OA32-012).";
    let pointer = "/paths/~1q/query/requestBody";
    let remedy = json!({"kind":"description","target":pointer});
    for body in [
        None,
        Some(json!({"required":true,"content":{"multipart/mixed":{"schema":{"type":"object"}}}})),
        Some(json!({"content":{"text/plain; charset=iso-8859-1":{}}})),
    ] {
        let op = api["paths"]["/q"]["query"].as_object_mut().unwrap();
        if let Some(body) = body {
            op.insert("requestBody".into(), body);
        } else {
            op.remove("requestBody");
        }
        let fresh = pulled(KIND_32, &api.to_string()).await;
        let offer = Offer::new(&fresh);
        assert!(offer.data("find").is_null());
        let omitted = offer.result["report"]["omitted"].as_array().unwrap();
        assert_eq!(omitted.len(), 1);
        let row = &omitted[0];
        assert_eq!(row["status"], "excluded");
        assert_eq!(row["rule"], "OA32-012");
        assert_eq!(row["reasonCode"], format!("openbindings.openapi.{key}"));
        assert_eq!(row["details"]["class"], "excluded");
        assert_eq!(row["details"]["remedy"], remedy);
        assert_eq!(row["message"], message);
        let (result, _) = report(described(&held, &api)).await;
        let existing = entry(&result, "find.api");
        assert_eq!(existing["status"], "unassessed");
        assert_eq!(existing["reasonCode"], row["reasonCode"]);
        assert_eq!(existing["message"], message);
        assert_eq!(existing["details"]["remedy"], remedy);
        for map in [None, Some(json!({})), Some(json!({"body":"payload"}))] {
            let mut binding = json!({"path":"/q","method":"query"});
            if let Some(map) = map {
                binding["input"] = map;
            }
            let request = sdk::request(KIND_32, &sdk::source_data(&api, None), &binding, None);
            let Preflight::Refused(preflight) =
                sdk::checked_preflight(&provider, &request).unwrap()
            else {
                panic!("QUERY without an admissible content declaration reached context");
            };
            let input = JsonValue::parse(r#"{"payload":"test"}"#).unwrap();
            let Call::Refused(invocation) =
                provider.call_result(&request, Some(&input)).await.unwrap()
            else {
                panic!("QUERY without an admissible content declaration reached dispatch");
            };
            for refusal in [preflight, invocation] {
                assert_eq!(refusal.code(), key);
                assert_eq!(refusal.class(), Some(RefusalClass::Excluded));
                assert_eq!(refusal.message(), Some(message));
                assert_eq!(refusal.remedy().kind(), "description");
                assert_eq!(refusal.remedy().target(), pointer);
            }
        }
    }
    api["paths"]["/q"]["query"]["requestBody"] = json!({"required":false,
        "content":{"text/event-stream":{},"text/plain":{}}});
    api["servers"] = json!([{"url":"https://example.test"}]);
    // The excluded key counts, since a QUERY's type is part of what it asks (OA32-021).
    let fresh = pulled(KIND_32, &api.to_string()).await;
    assert!(Offer::new(&fresh).data("find").is_null());
    // A list of parts is content that the kind sends (OA32-042).
    api["paths"]["/q"]["query"]["requestBody"] =
        json!({"required":true,"content":{"multipart/mixed":{}}});
    let fresh = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&fresh);
    let payload = &offer.operation("find")["input"]["properties"]["payload"];
    assert_eq!(payload["type"], "array");
    api["paths"]["/q"]["query"]["requestBody"] =
        json!({"required":false,"content":{"text/plain":{}}});
    let fresh = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&fresh);
    assert_eq!(
        offer.operation("find")["input"]["required"],
        json!(["payload"])
    );
    let (wire, _) = run(
        &fresh.document,
        "find",
        r#"{"payload":""}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.method, "QUERY");
    assert_eq!(wire.header("content-type"), Some("text/plain"));
    assert_eq!(wire.body.as_deref(), Some(&[][..]));

    // A range can still carry a representation the binding elects explicitly.
    api["paths"]["/q"]["query"]["requestBody"] = json!({"content":{"multipart/*":{}}});
    let authored = edit(
        &described(&held, &api),
        &[Edit::set(
            &["bindings", "find.api", "data", "media"],
            value(&json!("multipart/form-data")),
        )],
    );
    let (wire, _) = run(
        &authored,
        "find",
        r#"{"payload":{"field":"present"}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.method, "QUERY");
    assert!(
        wire.header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
}

#[tokio::test]
async fn dated_openapi_32_form_offers_send_the_decoded_file() {
    for (kind, version) in [(KIND_31, "3.1.0"), (KIND_32, "3.2.0"), (KIND_32, "3.2.1")] {
        for suffix in ["2025-09-17", "2026-02-26", "unknown"] {
            let dialect = format!("https://spec.openapis.org/oas/3.2/dialect/{suffix}");
            let photo = if kind == KIND_31 {
                json!({"type":"string","format":"binary"})
            } else {
                json!({"type":"string","contentEncoding":"binary"})
            };
            let mut child = photo.clone();
            child["$id"] = json!("https://api.example.test/photo");
            child["$schema"] = json!(dialect);
            let fields = json!({"type":"object","properties":{"photo":photo},"required":["photo"]});
            let mut direct = fields.clone();
            direct["$schema"] = json!(dialect);
            for (route, schema) in [
                ("direct", direct.clone()),
                ("inherited", fields.clone()),
                ("composed", json!({"$schema":dialect,"allOf":[fields]})),
                ("referenced", json!({"$ref":"#/components/schemas/Upload"})),
                (
                    "child",
                    json!({"type":"object","properties":{"photo":child},"required":["photo"]}),
                ),
            ] {
                let mut api = json!({
                    "openapi":version, "info":{"title":"Upload","version":"1"},
                    "servers":[{"url":"https://api.example.test"}],
                    "paths":{"/x":{"post":{
                        "operationId":"upload", "responses":{"204":{"description":"sent"}},
                        "requestBody":{"required":true,"content":{"multipart/form-data":{"schema":schema}}}
                    }}}
                });
                if route == "referenced" {
                    api["components"] = json!({"schemas":{"Upload":direct}});
                }
                if route == "inherited" {
                    api["jsonSchemaDialect"] = json!(dialect);
                }
                let pulled = pulled(kind, &api.to_string()).await;
                let offer = Offer::new(&pulled);
                let label = format!("{version} {suffix} {route}");
                if suffix == "unknown" {
                    assert!(pulled.document.operation("upload").is_none(), "{label}");
                    assert_eq!(sdk::omissions(&pulled.result).len(), 1, "{label}");
                    continue;
                }
                assert_eq!(
                    offer.losses("upload"),
                    [
                        "openbindings.openapi.file-name-not-given",
                        "openbindings.openapi.form-member-octets"
                    ],
                    "{label}"
                );
                let payload = &offer.operation("upload")["input"]["properties"]["payload"];
                let record = if route == "composed" {
                    &payload["allOf"][0]
                } else {
                    payload
                };
                assert_eq!(record["properties"]["photo"]["type"], "string", "{label}");
                assert_eq!(record["required"], json!(["photo"]), "{label}");
                let (wire, _) = run(
                    &pulled.document,
                    "upload",
                    r#"{"payload":{"photo":"AP8="}}"#,
                    None,
                    reply(204, None, ""),
                )
                .await;
                let boundary = wire
                    .header("content-type")
                    .unwrap()
                    .strip_prefix("multipart/form-data; boundary=")
                    .unwrap();
                let mut expected = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .into_bytes();
                expected.extend_from_slice(&[0, 255]);
                expected.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
                assert_eq!(wire.body.as_deref(), Some(expected.as_slice()), "{label}");
            }
        }
    }
}

#[tokio::test]
async fn duplicate_anchors_affect_only_dependent_uploads() {
    for (kind, version, uri) in [
        (
            KIND_31,
            "3.1.2",
            "https://spec.openapis.org/oas/3.1/dialect/base",
        ),
        (
            KIND_32,
            "3.2.1",
            "https://spec.openapis.org/oas/3.2/dialect/2025-09-17",
        ),
        (
            KIND_32,
            "3.2.1",
            "https://spec.openapis.org/oas/3.2/dialect/2026-02-26",
        ),
    ] {
        for (reference, should_send) in [
            ("https://schema.example/test#binding", false),
            ("#/components/schemas/Test/$defs/first", true),
        ] {
            let api=json!({"openapi":version, "info":{"title":"Test","version":"1"},
                "servers":[{"url":"https://api.example.test"}],
                "components":{"schemas":{"Test":{"$id":"https://schema.example/test","$schema":uri,"$defs":{
                    "first":{"$anchor":"binding","type":"object","properties":{"name":{"type":"string"}}},
                    "second":{"$dynamicAnchor":"binding","type":"boolean"}
                }}}},
                "paths":{
                    "/health":{"get":{"operationId":"health","responses":{"204":{"description":"ok"}}}},
                    "/upload":{"post":{"operationId":"upload","responses":{"204":{"description":"ok"}},
                      "requestBody":{"required":true,"content":{"multipart/form-data":{"schema":{"$ref":reference}}}}
                    }}
                }
            }).to_string();
            let pull = pulled(kind, &api).await;
            assert!(pull.document.operation("health").is_some());
            assert_eq!(
                pull.document.operation("upload").is_some(),
                should_send,
                "{version} {reference} {}",
                Offer::new(&pull).result
            );
            for (path, method, body, success) in [
                ("/health", "get", "{}", true),
                ("/upload", "post", r#"{"body":{"name":"Ada"}}"#, should_send),
            ] {
                let seen = Seen::default();
                let adapter =
                    OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
                let request = sdk::request(
                    kind,
                    &data(&api),
                    &json!({"path":path,"method":method}),
                    None,
                );
                let out = sdk::values(&adapter, request, &[body]).await;
                assert_eq!(
                    seen.borrow().len(),
                    usize::from(success),
                    "{version} {path} {reference}"
                );
                assert_eq!(out.is_ok(), success);
                if path == "/upload" && success {
                    assert!(
                        seen.borrow()[0]
                            .body
                            .as_ref()
                            .unwrap()
                            .windows(3)
                            .any(|v| v == b"Ada")
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn pulled_paths_bind_parameter_names_containing_delimiters() {
    for name in ["a?b", "a#b"] {
        let path = format!("/items/{{{name}}}?v=1#ignored");
        let api = json!({"openapi":"3.2.1","info":{"title":"Items","version":"1"},
            "servers":[{"url":"https://api.example"}],
            "paths":{path:{"get":{"operationId":"read","parameters":[
                {"name":name,"in":"path","required":true,"schema":{"type":"string"}}
            ],"responses":{"204":{"description":"empty"}}}}}});
        let result = pulled(KIND_32, &api.to_string()).await;
        let input = json!({name:"value"}).to_string();
        let (wire, _) = run(&result.document, "read", &input, None, reply(204, None, "")).await;
        assert_eq!(wire.target, "https://api.example/items/value?v=1");
    }
}

/// The reason code a sequential response discloses for what its schema says of the whole
/// sequence, which no one-record value carries.
const SEQUENCE_LOSS: &str = "openbindings.openapi.sequence-constraints-not-projected";

#[tokio::test]
async fn a_sequence_pull_projects_each_record_and_discloses_the_whole_sequence_schema() {
    // Each value is one record, for which `itemSchema` holds, and the
    // whole sequence's `minItems` constrains no value, so it is left out and disclosed.
    for media in [
        "application/jsonl",
        "application/x-ndjson",
        "application/json-seq",
        "application/geo+json-seq",
    ] {
        let api = json!({"openapi":"3.2.1","info":{"title":"Media","version":"1"},
            "servers":[{"url":"https://stream.example"}],"paths":{"/items":{"get":{"operationId":"items",
                "responses":{"200":{"description":"ok","content":{(media):{
                    "schema":{"type":"array","minItems":2},
                    "itemSchema":{"$ref":"#/components/schemas/Number"}
                }}}}}}},"components":{"schemas":{"Number":{"type":"integer"}}}});
        let doc = pulled(KIND_32, &api.to_string()).await;
        let offer = Offer::new(&doc);
        assert_eq!(offer.data("items")["responseMedia"], media, "{media}");
        assert_eq!(
            offer.operation("items")["output"],
            json!({"$ref":"#/schemas/Number"}),
            "{media} {}",
            offer.result
        );
        assert!(
            offer.losses("items").contains(&SEQUENCE_LOSS.to_owned()),
            "{media} {}",
            offer.result
        );
        for (text, expect) in [
            ("1", true),
            ("2", true),
            ("[1]", false),
            ("[]", false),
            ("false", false),
            ("1.5", false),
        ] {
            assert_eq!(
                satisfies(&doc.document, "items", true, text),
                expect,
                "{media} {text} {}",
                offer.operation("items")
            );
        }
        let body = if media.ends_with("-seq") {
            "\x1e1\n\x1e2\n"
        } else {
            "1\n2\n"
        };
        let (wire, out) = run(
            &doc.document,
            "items",
            "{}",
            None,
            reply(200, Some(media), body),
        )
        .await;
        assert_eq!(wire.header("accept"), Some(media));
        assert_eq!(out, ["1", "2"], "{media}");
        for value in &out {
            assert!(satisfies(&doc.document, "items", true, value), "{media}");
        }
    }

    // An ordinary JSON array is one whole value: its count and items stay constraints of the
    // output, and nothing of it is disclosed as lost.
    let api = json!({"openapi":"3.2.1","info":{"title":"Media","version":"1"},
        "servers":[{"url":"https://stream.example"}],"paths":{"/items":{"get":{"operationId":"items",
            "responses":{"200":{"description":"ok","content":{"application/json":{
                "schema":{"type":"array","minItems":2,"items":{"$ref":"#/components/schemas/Number"}}
            }}}}}}},"components":{"schemas":{"Number":{"type":"integer"}}}});
    let doc = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&doc);
    assert_eq!(offer.data("items")["responseMedia"], "application/json");
    assert_eq!(
        offer.operation("items")["output"],
        json!({"type":"array","minItems":2,"items":{"$ref":"#/schemas/Number"}}),
        "{}",
        offer.result
    );
    assert!(
        !offer.losses("items").contains(&SEQUENCE_LOSS.to_owned()),
        "{}",
        offer.result
    );
    for (text, expect) in [
        ("[1,2]", true),
        ("[1,2,3]", true),
        ("[1]", false),
        ("[1,false]", false),
        ("1", false),
    ] {
        assert_eq!(
            satisfies(&doc.document, "items", true, text),
            expect,
            "application/json {text}"
        );
    }
    let (wire, out) = run(
        &doc.document,
        "items",
        "{}",
        None,
        reply(200, Some("application/json"), "[1,2]"),
    )
    .await;
    assert_eq!(wire.header("accept"), Some("application/json"));
    assert_eq!(out, ["[1,2]"]);
}

#[tokio::test]
async fn a_sequence_maps_each_record_once_and_a_late_failure_keeps_the_delivered_prefix() {
    let api = json!({"openapi":"3.2.1","info":{"title":"Items","version":"1"},"servers":[{"url":"https://stream.example"}],
        "paths":{"/items":{"get":{"responses":{"200":{"description":"ok","content":{"application/x-ndjson":{}}}}}}}});
    let response = openbindings_openapi::CODE_RESPONSE;
    let failed = "ERR_EXECUTION_FAILED";
    let sum = "$sum($)";
    let fails_on_two = "$sum($) = 2 ? $error('two') : $sum($)";
    type Case<'a> = (
        u16,
        &'a str,
        bool,
        &'a str,
        &'a [&'a str],
        Result<(), &'a str>,
    );
    let cases: [Case<'_>; 9] = [
        // Each record is mapped alone: 1 then 2, never their sum.
        (200, "1\n2\n", true, sum, &["1", "2"], Ok(())),
        (200, "1\n2\n", true, "$count($)", &["1", "1"], Ok(())),
        // An empty sequence gives no value and maps nothing.
        (200, "", true, "$count($)", &[], Ok(())),
        // A body cut off in its third record delivers the two that ended.
        (200, "1\n2\n3", false, sum, &["1", "2"], Err(failed)),
        // A malformed record after a delivered one keeps that value, then fails.
        (200, "1\n{\n", true, sum, &["1"], Err(response)),
        // A record left incomplete at the end of a complete body is never delivered.
        (200, "1\n[2", true, sum, &["1"], Err(response)),
        // A mapping that fails on a later record keeps the earlier value and reads no further.
        (200, "1\n2\n3\n", true, fails_on_two, &["1"], Err(response)),
        // A failure response's sequence is read whole, as one array.
        (422, "1\n2\n", true, sum, &["2"], Ok(())),
        (422, "1\n{\n", true, sum, &["0"], Ok(())),
    ];
    for (status, body, complete, output, values, end) in cases {
        let label = format!("{status} {body:?} {complete} {output}");
        let mut answer = reply(status, Some("application/x-ndjson"), body);
        if !complete {
            answer.state = BodyState::Truncated;
        }
        let request = sdk::request(
            KIND_32,
            &sdk::source_data(&api, None),
            &json!({
                "path":"/items","method":"get","output":output,"failure":"$count($)"
            }),
            None,
        );
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), answer));
        let (out, terminal) = sdk::drive(&provider, request, &["{}"]).await;
        assert_eq!(out, values, "{label}");
        match end {
            Ok(()) => terminal.unwrap_or_else(|e| panic!("{label}: {}", e.code())),
            Err(code) => assert_eq!(terminal.unwrap_err().code(), code, "{label}"),
        }
        assert_eq!(seen.borrow().len(), 1, "{label}");
    }
}

#[tokio::test]
async fn negotiation_keys_alone_do_not_establish_a_response_projection() {
    let mut api = json!({"openapi":"3.2.1","info":{"title":"Media","version":"1"},
        "servers":[{"url":"https://items.example"}],"paths":{"/items":{"get":{"operationId":"items",
        "responses":{"200":{"$ref":"#/components/responses/Body"}}}}},
        "components":{"responses":{"Body":{"content":{"application/json":{"$ref":"#/components/mediaTypes/Item"}}}}}});
    let result = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&result);
    assert!(offer.operation("items").is_null(), "{}", offer.result);
    assert_eq!(
        offer.result["report"]["omitted"][0]["reasonCode"],
        "openbindings.openapi.operation-description-unavailable",
        "{}",
        offer.result
    );
    api["components"]["mediaTypes"]["Item"] = json!({"schema":{"type":"string"}});
    let result = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&result);
    assert_eq!(
        offer.operation("items")["output"]["type"],
        "string",
        "{}",
        offer.result
    );

    let saved = parse(&result.document.value().text());
    api["components"]
        .as_object_mut()
        .unwrap()
        .remove("mediaTypes");
    let (changed, after) = report(described(&result.document, &api)).await;
    let row = entry(&changed, "items.api");
    assert_eq!(row["status"], "unassessed", "{row}");
    assert_eq!(
        row["reasonCode"], "openbindings.openapi.operation-description-unavailable",
        "{row}"
    );
    let updated = parse(&after.document.value().text());
    for key in ["bindings", "operations", "schemas"] {
        assert_eq!(updated[key], saved[key], "{key}");
    }
}

#[tokio::test]
async fn negotiation_keeps_media_keys_attached_to_their_resolved_schemas() {
    let mut api = json!({"openapi":"3.2.1","info":{"title":"Media","version":"1"},
    "servers":[{"url":"https://items.example"}],"paths":{"/items":{"get":{"operationId":"items",
    "responses":{"200":{"content":{"bad":false,"application/x-ndjson":{"$ref":"#/components/mediaTypes/List"}}}}}}},
    "components":{"mediaTypes":{"List":{"$ref":"#/components/mediaTypes/Records"},"Records":{
        "schema":{"type":"array","minItems":2},"itemSchema":{"type":"integer"}
    }}}});
    // The sequence key keeps the item and whole-sequence schemas its reference chain
    // resolves to: each record is an integer, and the whole sequence's
    // count is disclosed, never written as a constraint of one record.
    let doc = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&doc);
    assert_eq!(offer.data("items")["responseMedia"], "application/x-ndjson");
    assert_eq!(
        offer.operation("items")["output"],
        json!({"type":"integer"}),
        "{}",
        offer.result
    );
    assert!(
        offer.losses("items").contains(&SEQUENCE_LOSS.to_owned()),
        "{}",
        offer.result
    );
    for (text, expect) in [("1", true), ("[1]", false), ("[]", false), ("false", false)] {
        assert_eq!(
            satisfies(&doc.document, "items", true, text),
            expect,
            "{text}"
        );
    }
    let (wire, out) = run(
        &doc.document,
        "items",
        "{}",
        None,
        reply(200, Some("application/x-ndjson"), "1\n2\n"),
    )
    .await;
    assert_eq!(wire.header("accept"), Some("application/x-ndjson"));
    assert_eq!(out, ["1", "2"]);

    // The same chain under an ordinary JSON key gives one whole array, its count kept.
    let mut json_api = api.clone();
    json_api["paths"]["/items"]["get"]["responses"]["200"]["content"] = json!({
        "bad":false,"application/json":{"$ref":"#/components/mediaTypes/List"}
    });
    json_api["components"]["mediaTypes"]["Records"] =
        json!({"schema":{"type":"array","minItems":2,"items":{"type":"integer"}}});
    let doc = pulled(KIND_32, &json_api.to_string()).await;
    let offer = Offer::new(&doc);
    assert_eq!(offer.data("items")["responseMedia"], "application/json");
    assert_eq!(
        offer.operation("items")["output"],
        json!({"type":"array","minItems":2,"items":{"type":"integer"}}),
        "{}",
        offer.result
    );
    assert!(
        !offer.losses("items").contains(&SEQUENCE_LOSS.to_owned()),
        "{}",
        offer.result
    );
    for (text, expect) in [("[1,2]", true), ("[1]", false), ("[1,false]", false)] {
        assert_eq!(
            satisfies(&doc.document, "items", true, text),
            expect,
            "application/json {text}"
        );
    }
    let (_, out) = run(
        &doc.document,
        "items",
        "{}",
        None,
        reply(200, Some("application/json"), "[1,2]"),
    )
    .await;
    assert_eq!(out, ["[1,2]"]);

    api["paths"]["/items"]["get"]["responses"]["200"]["content"] = json!({
        "application/*":{"$ref":"#/components/mediaTypes/One"}
    });
    api["components"]["mediaTypes"]["One"] = json!({"schema":{"type":"object"}});
    let doc = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&doc);
    assert_eq!(offer.data("items")["responseMedia"], "application/json");
    assert_eq!(offer.operation("items")["output"]["type"], "object");
}
#[tokio::test]
async fn swagger20_pull_wire_and_change() {
    use openbindings_openapi::KIND_20;
    let mut api = json!({"swagger":"2.0","info":{"title":"Items","version":"1"},
    "host":"legacy.example:444","basePath":"/v2","schemes":["https"],"produces":["application/json"],
    "definitions":{"Item":{"type":"object","required":["id"],"properties":{"id":{"type":"integer","minimum":0,"exclusiveMinimum":true}}}},
    "paths":{
        "/items/{id}":{"get":{"operationId":"read","parameters":[{"name":"id","in":"path","required":true,"type":"integer"},{"name":"q","in":"query","type":"string"}],"responses":{"200":{"description":"item","schema":{"$ref":"#/definitions/Item"}}}}},
        "/items":{"post":{"operationId":"write","consumes":["application/json"],"parameters":[{"name":"input","in":"body","required":true,"schema":{"$ref":"#/definitions/Item"}}],"responses":{"204":{"description":"done"}}}},
        "/form":{"post":{"operationId":"form","consumes":["multipart/form-data"],"parameters":[{"name":"file","in":"formData","required":true,"type":"file"}],"responses":{"204":{"description":"done"}}}}
    }});
    let result = pulled(KIND_20, &api.to_string()).await;
    assert!(!satisfies(
        &result.document,
        "read",
        false,
        r#"{"id":"seven"}"#
    ));
    assert_eq!(result.targets(), 3);
    assert_eq!(sdk::added(&result.result).len(), 3);
    assert_eq!(sdk::omissions(&result.result).len(), 0);
    let doc = result.document;
    assert!(satisfies(&doc, "read", false, r#"{"id":7,"q":"hi"}"#));
    assert!(!satisfies(&doc, "read", false, "{}"));
    assert!(satisfies(&doc, "read", true, r#"{"id":7}"#));
    assert!(!satisfies(&doc, "read", true, r#"{"id":0}"#));
    let (get, values) = run(
        &doc,
        "read",
        r#"{"id":7,"q":"hi"}"#,
        None,
        reply(200, Some("application/json"), r#"{"id":7}"#),
    )
    .await;
    assert_eq!(get.target, "https://legacy.example:444/v2/items/7?q=hi");
    assert_eq!(values, [r#"{"id":7}"#]);
    let (post, values) = run(
        &doc,
        "write",
        r#"{"payload":{"id":8}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(post.target, "https://legacy.example:444/v2/items");
    assert_eq!(post.text(), Some(r#"{"id":8}"#));
    assert!(values.is_empty());
    let (checked, _) = report(doc.clone()).await;
    assert!(
        checked["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "current"),
        "{checked}"
    );
    api["definitions"]["Item"]["properties"]["id"] = json!({"type":"string"});
    let (changed, _) = report(described(&doc, &api)).await;
    assert_eq!(entry(&changed, "Item")["status"], "stale", "{changed}");
}

#[tokio::test]
#[ignore = "requires both hash-checked publisher originals in ORIGINALS"]
async fn swagger20_originals() {
    use openbindings_invocation::CancellationToken;
    use openbindings_kind_description::{CheckSourceRequest, SourceCheckerExt};
    use openbindings_openapi::KIND_20;
    // The fixed Kubernetes original's added and omitted counts; Moby's are not fixed here.
    let counts = |name: &str| (name == "kubernetes.json").then_some((834, 110));
    for (name, total) in [("moby.yaml", 107), ("kubernetes.json", 944)] {
        let text = std::fs::read_to_string(
            std::path::Path::new(&std::env::var("ORIGINALS").unwrap()).join(name),
        )
        .unwrap();
        // The same local file, without a synthetic retrieval location. Discovery and
        // pull remain available. No credential is requested before a caller chooses
        // an origin, and no HTTP request can leave until that choice is explicit.
        let local = pulled(KIND_20, &text).await;
        let (name_id, base) = if name == "moby.yaml" {
            ("SystemPing", "https://chosen.example/v1.47")
        } else {
            ("getCodeVersion", "https://chosen.example")
        };
        assert_eq!(local.targets(), total);
        let seen = Seen::default();
        let provider = OpenApi::default()
            .with_transport(host(seen.clone(), reply(200, Some("text/plain"), "OK")));
        let req =
            || BindingRequest::new(local.document.clone(), format!("{name_id}.{}", sdk::SOURCE));
        let prior = sdk::values(&provider, req(), &["{}"]).await.unwrap_err();
        let need = sdk::challenge(&prior);
        assert!(sdk::base_url_offered(&need));
        assert!(sdk::server_choices(&need).is_empty());
        assert!(sdk::credential_origin(&need["schema"]).is_none());
        assert!(seen.borrow().is_empty());
        let explicit = req().with_context(sdk::context(&json!({"server":{"baseUrl":base}})));
        let result = sdk::values(&provider, explicit, &["{}"]).await;
        if name == "moby.yaml" {
            assert_eq!(result.unwrap(), [r#""OK""#]);
            assert_eq!(seen.borrow().len(), 1);
            assert_eq!(
                seen.borrow()[0].target,
                "https://chosen.example/v1.47/_ping"
            );
        } else {
            let need = sdk::challenge(&result.unwrap_err());
            assert_eq!(
                sdk::credential_origin(&need["schema"]).as_deref(),
                Some("https://chosen.example")
            );
            assert!(seen.borrow().is_empty());
        }
        if let Some((adds, omitted)) = counts(name) {
            assert_eq!(sdk::added(&local.result).len(), adds, "{name}");
            assert_eq!(sdk::omissions(&local.result).len(), omitted, "{name}");
        }
        let data =
            json!({"document":text,"location":"https://recorder.example/description"}).to_string();
        let provider = OpenApi::default();
        let request =
            CheckSourceRequest::new(KIND_20, Some(JsonValue::parse(&data).unwrap()), None).unwrap();
        let checked = provider
            .check_source(request, CancellationToken::new())
            .await
            .unwrap()
            .into_checked()
            .unwrap();
        assert_eq!(checked.data().unwrap().text(), data);
        let pull = sdk::pull_new(&provider, KIND_20, &data).await.unwrap();
        assert_eq!(
            sdk::added(&local.result).len(),
            sdk::added(&pull.result).len()
        );
        assert_eq!(
            sdk::omissions(&local.result).len(),
            sdk::omissions(&pull.result).len()
        );
        assert_eq!(pull.targets(), total);
        if let Some((adds, omitted)) = counts(name) {
            assert_eq!(sdk::added(&pull.result).len(), adds, "{name}");
            assert_eq!(sdk::omissions(&pull.result).len(), omitted, "{name}");
        }
        let doc = pull.document;
        if name == "moby.yaml" {
            let ctx = json!({"server":{"url":"https://recorder.example/v1.47"}});
            let (wire, values) = run(
                &doc,
                "SystemPing",
                "{}",
                Some(ctx),
                reply(200, Some("text/plain"), "OK"),
            )
            .await;
            assert_eq!(wire.target, "https://recorder.example/v1.47/_ping");
            assert_eq!(wire.header("accept"), Some("text/plain"));
            assert_eq!(values, [r#""OK""#]);
            assert!(satisfies(&doc, "SystemPing", true, &values[0]));
        } else {
            let seen = Seen::default();
            let provider =
                OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
            let request =
                BindingRequest::new(doc.clone(), format!("getCodeVersion.{}", sdk::SOURCE));
            let before = sdk::values(&provider, request, &["{}"]).await.unwrap_err();
            assert!(seen.borrow().is_empty());
            assert!(sdk::challenge(&before).to_string().contains("BearerToken"));
            let ctx = json!({"credentials":{"https://recorder.example":{"BearerToken":"Bearer placeholder"}}});
            let text = r#"{"major":"1","minor":"30","gitVersion":"v1.30.0","gitCommit":"fixture","gitTreeState":"clean","buildDate":"2024-04-17T00:00:00Z","goVersion":"go1.22","compiler":"gc","platform":"linux/amd64"}"#;
            let (wire, values) = run(
                &doc,
                "getCodeVersion",
                "{}",
                Some(ctx.clone()),
                reply(200, Some("application/json"), text),
            )
            .await;
            assert_eq!(wire.target, "https://recorder.example/version/");
            assert_eq!(wire.header("accept"), Some("application/json"));
            assert_eq!(wire.header("authorization"), Some("Bearer placeholder"));
            assert_eq!(values, [text]);
            assert!(satisfies(&doc, "getCodeVersion", true, text));
            let payload = r#"{"metadata":{"name":"trial"}}"#;
            let input = format!(r#"{{"payload":{payload}}}"#);
            assert!(satisfies(&doc, "createCoreV1Namespace", false, &input));
            let (wire, values) = run(
                &doc,
                "createCoreV1Namespace",
                &input,
                Some(ctx),
                reply(201, Some("application/json"), payload),
            )
            .await;
            assert_eq!(wire.target, "https://recorder.example/api/v1/namespaces");
            assert_eq!(wire.header("content-type"), Some("application/json"));
            assert_eq!(wire.text(), Some(payload));
            assert_eq!(values, [payload]);
            assert!(satisfies(&doc, "createCoreV1Namespace", true, &values[0]));
        }
        let (repeat, _) = report(doc).await;
        let rows = repeat["report"]["existing"].as_array().unwrap();
        let changed = rows.iter().filter(|row| row["status"] != "current").count();
        assert!(!rows.is_empty(), "{name}");
        assert_eq!(changed, 0, "{name}");
    }
}

#[tokio::test]
async fn swagger20_local_base_is_context_only_when_unresolved() {
    use openbindings_openapi::{KIND_20, Options, Preflight};
    let empty = json!({"swagger":"2.0","info":{"title":"Local","version":"1"},"basePath":"/old","paths":{"/ping":{"get":{"operationId":"ping","responses":{"204":{"description":"done"}}}}}});
    for (host_name, scheme) in [
        (None, None),
        (Some("other.example"), None),
        (None, Some("https")),
    ] {
        let mut doc = empty.clone();
        if let Some(name) = host_name {
            doc["host"] = json!(name);
        }
        if let Some(s) = scheme {
            doc["schemes"] = json!([s]);
        }
        let result = pulled(KIND_20, &doc.to_string()).await;
        assert_eq!(result.targets(), 1);
        assert_eq!(sdk::added(&result.result).len(), 1);
        assert!(sdk::omissions(&result.result).is_empty());
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
        let request =
            || BindingRequest::new(result.document.clone(), format!("ping.{}", sdk::SOURCE));
        let Preflight::Challenge(predicted) =
            sdk::checked_preflight(&provider, &request()).unwrap()
        else {
            panic!("missing base was not challenged")
        };
        let expected = parse(&predicted.value().value().text());
        assert!(sdk::base_url_offered(&expected));
        assert!(sdk::server_choices(&expected).is_empty());
        assert_eq!(expected["schema"]["required"], json!(["server"]));
        assert_eq!(
            expected["schema"]["properties"].as_object().unwrap().len(),
            1
        );
        for carried in [
            None,
            Some(json!({"server":{"url":"https://invented.example"}})),
        ] {
            let mut req = request();
            if let Some(value) = carried {
                req = req.with_context(sdk::context(&value));
            }
            let error = sdk::values(&provider, req, &["{}"]).await.unwrap_err();
            assert_eq!(sdk::challenge(&error), expected);
        }
        let bad = request().with_context(sdk::context(&json!({"server":{"baseUrl":"relative"}})));
        assert!(sdk::values(&provider, bad, &["{}"]).await.is_err());
        let mut restricted_options = Options::default();
        restricted_options.caller_base_url = false;
        let restricted = OpenApi::new(restricted_options)
            .unwrap()
            .with_transport(host(seen.clone(), reply(204, None, "")));
        let Preflight::Refused(why) = sdk::checked_preflight(&restricted, &request()).unwrap()
        else {
            panic!("host policy must refuse")
        };
        assert_eq!(why.code(), "server-needs-base-url");
        let explicit = || {
            request().with_context(sdk::context(
                &json!({"server":{"baseUrl":"https://chosen.example/new"}}),
            ))
        };
        assert!(sdk::values(&restricted, explicit(), &["{}"]).await.is_err());
        assert!(seen.borrow().is_empty());
        assert!(matches!(
            sdk::checked_preflight(&provider, &explicit()).unwrap(),
            Preflight::Ready
        ));
        assert!(seen.borrow().is_empty());
        assert!(
            sdk::values(&provider, explicit(), &["{}"])
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(seen.borrow()[0].target, "https://chosen.example/new/ping");
        // With a known location, only missing parts are inherited.
        let resolved = sdk::pull_new(
            &provider,
            KIND_20,
            &sdk::source_data(&doc, Some("http://docs.example/spec.json")),
        )
        .await
        .unwrap();
        let (wire, _) = run(&resolved.document, "ping", "{}", None, reply(204, None, "")).await;
        assert_eq!(
            wire.target,
            format!(
                "{}://{}/old/ping",
                scheme.unwrap_or("http"),
                host_name.unwrap_or("docs.example")
            )
        );
    }
    let mut bad = empty.clone();
    bad["basePath"] = json!("{{AppSubUrl}}/api");
    let invalid = pulled(KIND_20, &bad.to_string()).await;
    assert_eq!(sdk::omissions(&invalid.result).len(), 1);
    assert!(sdk::added(&invalid.result).is_empty());
}

#[tokio::test]
async fn swagger20_repeated_query() {
    use openbindings_openapi::KIND_20;
    let mut api = json!({"swagger":"2.0","info":{"title":"Lists","version":"1"},
        "host":"legacy.example","schemes":["https"],"paths":{"/list":{"get":{
        "operationId":"list","parameters":[{"in":"query","name":"tag","type":"array",
        "items":{"type":"string","minLength":2},"collectionFormat":"multi"}],
        "responses":{"204":{"description":"empty"}}}}}});
    let result = pulled(KIND_20, &api.to_string()).await;
    assert_eq!(sdk::added(&result.result).len(), 1, "unexpected omission");
    let doc = result.document;
    let input = r#"{"tag":["a,b","&=","é +%","a,b"]}"#;
    assert!(satisfies(&doc, "list", false, input));
    assert!(!satisfies(&doc, "list", false, r#"{"tag":["x"]}"#));
    assert!(!satisfies(&doc, "list", false, r#"{"tag":"scalar"}"#));
    let (get, _) = run(&doc, "list", input, None, reply(204, None, "")).await;
    assert_eq!(
        get.target,
        "https://legacy.example/list?tag=a%2Cb&tag=%26%3D&tag=%C3%A9%20%2B%25&tag=a%2Cb"
    );
    let (get, _) = run(&doc, "list", r#"{"tag":["x"]}"#, None, reply(204, None, "")).await;
    assert_eq!(get.target, "https://legacy.example/list?tag=x");
    let (get, _) = run(&doc, "list", r#"{"tag":"x"}"#, None, reply(204, None, "")).await;
    assert_eq!(get.target, "https://legacy.example/list?tag=x");
    let (get, _) = run(&doc, "list", "{}", None, reply(204, None, "")).await;
    assert_eq!(get.target, "https://legacy.example/list");
    for bad in ["null", "[]", "[null]", "[1,null]", "{}", "[{}]", "[[1]]"] {
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
        let req = BindingRequest::new(doc.clone(), format!("list.{}", sdk::SOURCE));
        let value = format!(r#"{{"tag":{bad}}}"#);
        assert!(
            sdk::values(&provider, req, &[&value]).await.is_err(),
            "{bad}"
        );
        assert!(seen.borrow().is_empty(), "{bad}");
    }
    let (checked, _) = report(doc.clone()).await;
    assert!(
        checked["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "current"),
        "{checked}"
    );
    api["paths"]["/list"]["get"]["parameters"][0]["items"]["minLength"] = json!(3);
    let (changed, _) = report(described(&doc, &api)).await;
    assert!(
        changed["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["status"] == "stale"),
        "{changed}"
    );
    // Every other format joins the items, an array inside the array by its own (OA20-022).
    for (format, target) in [
        ("csv", "https://legacy.example/list?tag=abc,def"),
        ("pipes", "https://legacy.example/list?tag=abc%7Cdef"),
        ("ssv", "https://legacy.example/list?tag=abc%20def"),
        ("tsv", "https://legacy.example/list?tag=abc%09def"),
    ] {
        api["paths"]["/list"]["get"]["parameters"][0]["collectionFormat"] = json!(format);
        let offered = pulled(KIND_20, &api.to_string()).await;
        let input = r#"{"tag":["abc","def"]}"#;
        let (get, _) = run(&offered.document, "list", input, None, reply(204, None, "")).await;
        assert_eq!(get.target, target);
        let mut nested = api.clone();
        nested["paths"]["/list"]["get"]["parameters"][0]["items"] =
            json!({"type":"array","items":{"type":"string"}});
        let offered = pulled(KIND_20, &nested.to_string()).await;
        assert!(sdk::omissions(&offered.result).is_empty());
        let input = r#"{"tag":[["abc"],"def"]}"#;
        let (get, _) = run(&offered.document, "list", input, None, reply(204, None, "")).await;
        assert_eq!(get.target, target);
    }
}

fn swagger_responses(method: &str, responses: Value) -> Value {
    json!({"swagger":"2.0","info":{"title":"Legacy","version":"1"},
        "host":"legacy.example","schemes":["https"],
        "paths":{"/ping":{(method):{"operationId":"ping","responses":responses}}}})
}

#[tokio::test]
async fn swagger_no_content_keeps_the_operation_and_a_selector_needs_only_produces() {
    use openbindings_openapi::{KIND_20, Preflight};
    let body = json!({"description":"declared","schema":{"type":"integer"}});
    for (method, status, responses) in [
        ("head", 200, json!({"200":body})),
        ("head", 200, json!({"default":body})),
        ("get", 204, json!({"204":body})),
        ("get", 205, json!({"205":body})),
        (
            "get",
            200,
            json!({"200":{"description":"empty"},"304":body}),
        ),
        // A range is not a Swagger response key. It cannot supply missing content.
        (
            "get",
            204,
            json!({"204":{"description":"empty"},"2XX":body}),
        ),
    ] {
        let mut api = swagger_responses(method, responses);
        for with_media in [false, true] {
            if with_media {
                api["produces"] = json!(["application/json", "text/plain"]);
            }
            let pull = pulled(KIND_20, &api.to_string()).await;
            let offer = Offer::new(&pull);
            assert!(offer.operation("ping").is_object(), "{api}");
            assert!(offer.operation("ping").get("output").is_none());
            assert!(offer.data("ping").get("responseMedia").is_none());
            let (wire, values) =
                run(&pull.document, "ping", "{}", None, reply(status, None, "")).await;
            assert!(values.is_empty());
            // The field lists `produces` whatever the responses declare (OA20-041).
            let accept = with_media.then_some("application/json, text/plain");
            assert_eq!(wire.header("accept"), accept);
            let (current, _) = report(pull.document.clone()).await;
            assert_eq!(entry(&current, "ping.api")["status"], "current");

            let held = edit(
                &pull.document,
                &[
                    Edit::set(
                        &["bindings", "ping.api", "data", "responseMedia"],
                        value(&json!("application/json")),
                    ),
                    Edit::set(
                        &["operations", "ping", "output"],
                        value(&json!({"type":"integer","minimum":99})),
                    ),
                ],
            );
            let request = BindingRequest::new(held.clone(), "ping.api");
            let checked = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
            let (refresh, prospective) = report(held).await;
            let row = entry(&refresh, "ping.api");
            assert_eq!(row["status"], "stale");
            assert_eq!(row["change"], "breaking");
            // The selector is compared with what `produces` lists alone (OA20-041).
            if with_media {
                assert!(matches!(checked, Preflight::Ready), "{checked:?}");
                assert!(!row.to_string().contains("response-media-unmatched"));
            } else {
                let Preflight::Refused(refusal) = checked else {
                    panic!("expected rejection of a selector produces does not list")
                };
                assert_eq!(refusal.code(), "response-media-unmatched");
                assert_eq!(
                    row["notices"][0]["code"],
                    "openbindings.openapi.response-media-unmatched"
                );
                assert!(row["proposal"]["data"].get("responseMedia").is_none());
            }
            assert_eq!(row["proposal"]["remove"], json!(["output"]));
            // A proposal is not permission to change the authored contract.
            assert!(!satisfies(&prospective.document, "ping", true, "1"));
            assert!(satisfies(&prospective.document, "ping", true, "99"));
        }
    }
}

#[tokio::test]
async fn swagger_success_content_follows_status_precedence_and_preserves_failures() {
    use openbindings_openapi::KIND_20;
    let body = json!({"description":"declared","schema":{"type":"integer"}});
    let mut shadowed = json!({"default":body});
    for n in (200..300).filter(|c| !matches!(c, 204 | 205)) {
        shadowed[n.to_string()] = json!({"description":"empty"});
    }
    for (responses, success) in [
        (json!({"200":body,"205":body}), true),
        (json!({"204":{"description":"empty"},"default":body}), true),
        (json!({"204":{"description":"empty"},"400":body}), false),
        // Default still covers failures, but no success that could carry content.
        (shadowed, false),
    ] {
        let mut api = swagger_responses("get", responses);
        // Without `produces` the operation is offered too, and what a success gives stays open.
        let unlisted = pulled(KIND_20, &api.to_string()).await;
        assert!(unlisted.document.operation("ping").is_some());
        let said = sdk::result_json(&unlisted.result)["report"].to_string();
        assert_eq!(said.contains("response-media-unlisted"), success);
        api["produces"] = json!(["application/json"]);
        let pull = pulled(KIND_20, &api.to_string()).await;
        let offer = Offer::new(&pull);
        assert_eq!(offer.data("ping").get("responseMedia").is_some(), success);
        assert_eq!(offer.operation("ping").get("output").is_some(), success);
        let (current, _) = report(pull.document.clone()).await;
        assert_eq!(entry(&current, "ping.api")["status"], "current");
        let (wire, values) = run(&pull.document, "ping", "{}", None, reply(204, None, "")).await;
        assert!(values.is_empty());
        assert_eq!(wire.header("accept"), Some("application/json"));
        if success {
            let (_, values) = run(
                &pull.document,
                "ping",
                "{}",
                None,
                reply(200, Some("application/json"), "5"),
            )
            .await;
            assert_eq!(values, ["5"]);
            assert!(!satisfies(&pull.document, "ping", true, "false"));
        }
    }
}

#[tokio::test]
async fn swagger_205_content_is_still_a_service_failure() {
    let api = swagger_responses(
        "get",
        json!({"205":{"description":"empty","schema":{"type":"integer"}}}),
    );
    let pull = pulled(openbindings_openapi::KIND_20, &api.to_string()).await;
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(
        seen.clone(),
        reply(205, Some("application/json"), "5"),
    ));
    let request = BindingRequest::new(pull.document, "ping.api");
    let (out, end) = sdk::drive(&provider, request, &["{}"]).await;
    assert_eq!(seen.borrow().len(), 1);
    assert!(out.is_empty());
    assert_eq!(end.unwrap_err().code(), openbindings_openapi::CODE_RESPONSE);
}

fn patch_api(consumes: Value) -> Value {
    json!({"swagger":"2.0","info":{"title":"Patches","version":"1"},
    "host":"updates.example","basePath":"/v2","schemes":["https"],"consumes":consumes,
    "paths":{"/items":{"patch":{"operationId":"patchItem",
        "parameters":[{"name":"body","in":"body","required":true,"schema":{}}],
        "responses":{"204":{"description":"done"}}}}}})
}

#[tokio::test]
async fn swagger_mixed_consumes_requires_authored_json_selection() {
    use openbindings_openapi::KIND_20;
    let patch = "application/json-patch+json";
    let merge = "application/merge-patch+json";
    let strategic = "application/strategic-merge-patch+json";
    let yaml = "application/apply-patch+yaml";
    let binding = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    for choices in [
        json!([patch, merge, strategic, yaml]),
        json!([yaml, strategic, merge, patch]),
        json!([merge, yaml]),
    ] {
        let api = patch_api(choices.clone());
        let pull = pulled(KIND_20, &api.to_string()).await;
        assert_eq!(pull.targets(), 1);
        assert!(sdk::added(&pull.result).is_empty());
        assert_eq!(
            sdk::omissions(&pull.result)[0].2,
            "openbindings.openapi.request-media-unchosen"
        );
        let note = &sdk::result_json(&pull.result)["report"]["omitted"][0];
        assert!(
            note.to_string().contains("/media") && note.to_string().contains(merge),
            "{note}"
        );
        for payload in [json!({"payload":[]}), json!({"payload":{"update":true}})] {
            sdk::assert_refused(KIND_20, &api, &binding, &payload, "request-media-unchosen").await;
        }
        let mut choice = binding.clone();
        choice["media"] = json!("application/other+json");
        let encoded = json!({"payload":"e30="});
        sdk::assert_refused(KIND_20, &api, &choice, &encoded, "media-unmatched").await;
        // YAML is neither JSON nor text, so its value is the Base64 of its octets.
        choice["media"] = json!(yaml);
        let request = sdk::request(KIND_20, &sdk::source_data(&api, None), &choice, None);
        let (ok, why, sent) = outcome(request, &encoded.to_string()).await;
        assert!(ok && sent.len() == 1, "{choices}: {why} {sent:?}");
        assert_eq!(sent[0].header("content-type"), Some(yaml), "{choices}");
        assert_eq!(sent[0].text(), Some("{}"), "{choices}");
        for media in choices
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .filter(|m| *m != yaml)
        {
            let selected = if media == merge {
                "APPLICATION/Merge-Patch+JSON"
            } else {
                media
            };
            let mut choice = binding.clone();
            choice["media"] = json!(selected);
            let payload = if media == patch {
                json!([{"op":"remove","path":"/obsolete"}])
            } else {
                json!({"nested":{"exact":9007199254740993u64}})
            };
            let body = json!({"payload":payload}).to_string();
            let source = sdk::source_data(&api, None);
            let seen = Seen::default();
            let provider =
                OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
            let result = sdk::values(
                &provider,
                sdk::request(KIND_20, &source, &choice, None),
                &[&body],
            )
            .await
            .unwrap();
            assert!(result.is_empty());
            let seen = seen.borrow();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].target, "https://updates.example/v2/items");
            assert_eq!(seen[0].method, "PATCH");
            assert_eq!(seen[0].header("content-type"), Some(selected));
            assert_eq!(seen[0].text(), Some(payload.to_string().as_str()));
        }
    }
}

#[tokio::test]
async fn swagger_mixed_consumes_preserves_overrides_and_independent_projections() {
    use openbindings_openapi::KIND_20;
    let json_type = "application/merge-patch+json";
    let yaml = "application/apply-patch+yaml";
    let mut api = patch_api(json!([json_type, yaml]));
    api["paths"]["/other"] =
        json!({"get":{"operationId":"other","responses":{"204":{"description":"done"}}}});
    let initial = pulled(KIND_20, &api.to_string()).await;
    assert_eq!(initial.targets(), 2);
    assert_eq!(sdk::added(&initial.result).len(), 1);
    assert_eq!(
        sdk::omissions(&initial.result)[0].2,
        "openbindings.openapi.request-media-unchosen"
    );
    assert!(initial.document.operation("other").is_some());
    let mut single = api.clone();
    single["paths"]["/items"]["patch"]["consumes"] = json!([json_type]);
    let selected = adopted(KIND_20, &single.to_string()).await;
    assert!(selected.operation("patchItem").is_some());
    let key = format!("patchItem.{}", sdk::SOURCE);
    let authored = edit(
        &selected,
        &[Edit::set(
            &["bindings", &key, "data", "media"],
            value(&json!(json_type)),
        )],
    );
    let mixed = described(&authored, &api);
    let (checked, _) = report(mixed.clone()).await;
    assert_eq!(entry(&checked, &key)["status"], "current", "{checked}");
    let (wire, _) = run(
        &mixed,
        "patchItem",
        r#"{"payload":{"value":1}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.header("content-type"), Some(json_type));
    let mut gone = api.clone();
    gone["consumes"] = json!(["application/other+json", yaml]);
    let (checked, _) = report(described(&mixed, &gone)).await;
    assert!(
        entry(&checked, &key)
            .to_string()
            .contains("media-unmatched"),
        "{checked}"
    );
    // An empty operation list clears the document's, so the explicit type is sent as written.
    let unelected = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    let mut binding = unelected.clone();
    binding["media"] = json!(json_type);
    api["paths"]["/items"]["patch"]["consumes"] = json!([]);
    let source = sdk::source_data(&api, None);
    let request = sdk::request(KIND_20, &source, &binding, None);
    let (ok, why, sent) = outcome(request, r#"{"payload":{"value":1}}"#).await;
    assert!(ok && sent.len() == 1, "{why} {sent:?}");
    assert_eq!(sent[0].method, "PATCH");
    assert_eq!(sent[0].target, "https://updates.example/v2/items");
    assert_eq!(sent[0].header("content-type"), Some(json_type));
    assert_eq!(sent[0].text(), Some(r#"{"value":1}"#));
    // Without media the body is refused before anything is sent.
    let request = sdk::request(KIND_20, &source, &unelected, None);
    let (ok, why, sent) = outcome(request, r#"{"payload":{"value":1}}"#).await;
    assert!(!ok && sent.is_empty(), "{why} {sent:?}");
    assert_eq!(why, "request-media-unchosen");
    // An entry that is no media type counts for nothing, and a repeated one once (OA20-027).
    for beside in ["invalid", json_type] {
        api["paths"]["/items"]["patch"]["consumes"] = json!([json_type, beside, yaml]);
        let request = sdk::request(KIND_20, &sdk::source_data(&api, None), &binding, None);
        let (ok, why, sent) = outcome(request, r#"{"payload":{"value":1}}"#).await;
        assert!(ok && sent.len() == 1, "{why} {sent:?}");
    }
    for invalid in [json!([json_type, 7]), json!([yaml])] {
        api["paths"]["/items"]["patch"]["consumes"] = invalid;
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
        let request = sdk::request(KIND_20, &sdk::source_data(&api, None), &binding, None);
        assert!(
            sdk::values(&provider, request, &[r#"{"payload":{}}"#])
                .await
                .is_err()
        );
        assert!(seen.borrow().is_empty());
    }
    // The elected type is listed beside a range, or beside a type only forms use.
    for listed in [
        json!(["*/*", json_type, yaml]),
        json!([json_type, "multipart/form-data"]),
    ] {
        api["paths"]["/items"]["patch"]["consumes"] = listed.clone();
        let request = sdk::request(KIND_20, &sdk::source_data(&api, None), &binding, None);
        let (ok, why, sent) = outcome(request, r#"{"payload":{}}"#).await;
        assert!(ok && sent.len() == 1, "{listed}: {why} {sent:?}");
        assert_eq!(sent[0].header("content-type"), Some(json_type), "{listed}");
        assert_eq!(sent[0].text(), Some("{}"), "{listed}");
    }
}

#[tokio::test]
async fn swagger_mixed_consumes_keeps_server_and_form_checks() {
    use openbindings_openapi::KIND_20;
    let json_type = "application/merge-patch+json";
    let yaml = "application/apply-patch+yaml";
    let mut api = patch_api(json!([json_type, yaml]));
    let mut binding = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    api.as_object_mut().unwrap().remove("host");
    let source = sdk::source_data(&api, None);
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
    let req = sdk::request(KIND_20, &source, &binding, None);
    let (state, why) = sdk::diagnosed(&provider, req, &[r#"{"payload":{}}"#]).await;
    assert!(state.is_err());
    assert_eq!(
        sdk::openapi(why.as_ref().unwrap())
            .refusal()
            .unwrap()
            .code(),
        "request-media-unchosen"
    );
    binding["media"] = json!(json_type);
    let req = sdk::request(KIND_20, &source, &binding, None);
    let e = sdk::values(&provider, req, &[r#"{"payload":{}}"#])
        .await
        .unwrap_err();
    assert!(sdk::base_url_offered(&sdk::challenge(&e)));
    assert!(seen.borrow().is_empty());
    // An optional body under the same election is sent; see the test below.
    let request = |param: Value| {
        let mut api = patch_api(json!([json_type, yaml]));
        api["paths"]["/items"]["patch"]["parameters"] = json!([param]);
        sdk::request(KIND_20, &sdk::source_data(&api, None), &binding, None)
    };
    // A form takes no `body` slot, and no form type is listed.
    let req = request(json!({"name":"x","in":"formData","type":"string","required":true}));
    assert!(
        sdk::values(&provider, req, &[r#"{"payload":{}}"#])
            .await
            .is_err()
    );
    assert!(seen.borrow().is_empty());
    // A 3.x `content` object means nothing on a Swagger body parameter and is ignored.
    let req = request(
        json!({"name":"body","in":"body","required":true,"schema":{},"content":{"text/plain":{}}}),
    );
    let (ok, why, sent) = outcome(req, r#"{"payload":{}}"#).await;
    assert!(ok && sent.len() == 1, "{why} {sent:?}");
    assert_eq!(sent[0].header("content-type"), Some(json_type));
    assert_eq!(sent[0].text(), Some("{}"));
}

#[tokio::test]
async fn swagger_mixed_consumes_optional_body_sends_only_the_authored_json_election() {
    use openbindings_openapi::KIND_20;
    let yaml = "application/apply-patch+yaml";
    let target = "https://updates.example/v2/items";
    let payload = json!({"nested":{"exact":9007199254740993u64}});
    let input = json!({"payload":payload}).to_string();
    let sent_body = payload.to_string();
    let unelected = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    let mut elected = unelected.clone();
    elected["media"] = json!(MERGE);
    for choices in [json!([MERGE, yaml]), json!([yaml, MERGE])] {
        let api = optional(patch_api(choices.clone()));
        let source = sdk::source_data(&api, None);
        let request = |binding: &Value| sdk::request(KIND_20, &source, binding, None);
        // The author's explicit JSON election sends exactly that type and payload, once.
        let (ok, why, sent) = outcome(request(&elected), &input).await;
        assert!(ok && sent.len() == 1, "{choices}: {why} {sent:?}");
        assert_eq!(sent[0].method, "PATCH", "{choices}");
        assert_eq!(sent[0].target, target, "{choices}");
        assert_eq!(sent[0].header("content-type"), Some(MERGE), "{choices}");
        assert_eq!(sent[0].text(), Some(sent_body.as_str()), "{choices}");
        // An absent optional body is sent bodiless, without a content type.
        let (ok, why, sent) = outcome(request(&elected), "{}").await;
        assert!(ok && sent.len() == 1, "{choices}: {why} {sent:?}");
        assert_eq!(sent[0].method, "PATCH", "{choices}");
        assert_eq!(sent[0].target, target, "{choices}");
        assert_eq!(sent[0].body, None, "{choices}");
        assert_eq!(sent[0].header("content-type"), None, "{choices}");
        // Without an election a supplied body is refused, never sent by order; a call
        // without one is sent once, bodiless.
        let (ok, why, sent) = outcome(request(&unelected), &input).await;
        assert!(!ok && sent.is_empty(), "{choices}: {why} {sent:?}");
        assert_eq!(why, "request-media-unchosen", "{choices}");
        let (ok, why, sent) = outcome(request(&unelected), "{}").await;
        assert!(ok && sent.len() == 1, "{choices}: {why} {sent:?}");
        assert_eq!(sent[0].method, "PATCH", "{choices}");
        assert_eq!(sent[0].target, target, "{choices}");
        assert_eq!(sent[0].body, None, "{choices}");
        assert_eq!(sent[0].header("content-type"), None, "{choices}");
        // An undeclared type refuses a supplied body as unchosen, not unmatched, and leaves
        // an optional one omissible.
        {
            let media = "application/other+json";
            let code = "request-media-unchosen";
            let mut choice = unelected.clone();
            choice["media"] = json!(media);
            let encoded = json!({"payload":"e30="}).to_string();
            let (ok, why, sent) = outcome(request(&choice), &encoded).await;
            assert!(!ok && sent.is_empty(), "{choices} {media}: {why} {sent:?}");
            assert_eq!(why, code, "{choices} {media}");
            let (ok, why, sent) = outcome(request(&choice), "{}").await;
            assert!(ok && sent.len() == 1, "{choices} {media}: {why} {sent:?}");
            assert_eq!(sent[0].method, "PATCH", "{choices} {media}");
            assert_eq!(sent[0].target, target, "{choices} {media}");
            assert_eq!(sent[0].body, None, "{choices} {media}");
            assert_eq!(sent[0].header("content-type"), None, "{choices} {media}");
        }
        // A missing host still challenges for a base URL before anything is sent.
        let mut hostless = api.clone();
        hostless.as_object_mut().unwrap().remove("host");
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
        let req = sdk::request(KIND_20, &sdk::source_data(&hostless, None), &elected, None);
        let e = sdk::values(&provider, req, &[&input]).await.unwrap_err();
        assert!(sdk::base_url_offered(&sdk::challenge(&e)), "{choices}");
        assert!(seen.borrow().is_empty(), "{choices}");
        // A pull never elects on the author's behalf. The target stays discoverable, its
        // optional body offered under no type.
        let fresh = pulled(KIND_20, &api.to_string()).await;
        let offer = Offer::new(&fresh);
        assert!(
            fresh.document.operation("patchItem").is_some(),
            "{choices}: {}",
            offer.result
        );
        let offered = offer.data("patchItem").clone();
        assert!(offered.is_object(), "{choices}: {}", offer.result);
        assert!(offered.get("media").is_none(), "{choices}: {offered}");
        assert!(
            offered["input"].get("body").is_none(),
            "{choices}: {offered}"
        );
    }
    // Refresh keeps the authored election through reordered choices and supplies none.
    let generated = adopted(KIND_20, &optional(patch_api(json!([MERGE]))).to_string()).await;
    let pinned = with_body_slot(&with_data(&generated, "media", json!(MERGE)));
    let bare = with_body_slot(&generated);
    for choices in [json!([MERGE, yaml]), json!([yaml, MERGE])] {
        let api = optional(patch_api(choices.clone()));
        let held = described(&pinned, &api);
        assert_current(&held).await;
        let (ok, why, sent) = outcome(BindingRequest::new(held, PATCH_KEY), &input).await;
        assert!(ok && sent.len() == 1, "{choices}: {why} {sent:?}");
        assert_eq!(sent[0].target, target, "{choices}");
        assert_eq!(sent[0].header("content-type"), Some(MERGE), "{choices}");
        assert_eq!(sent[0].text(), Some(sent_body.as_str()), "{choices}");
        let held = described(&bare, &api);
        assert_held_unproposed(&held, "request-media-unchosen").await;
        assert!(held_data(&held).get("media").is_none(), "{choices}");
        assert_body_unsent(&held, &input).await;
    }
    // Once the election is gone it is held for its author, never exchanged or dropped. Pull
    // reports it unmatched, while a call refuses only a supplied body, as unchosen, and
    // sends an absent one bodiless.
    for withdrawn in [
        json!([STRATEGIC, yaml]),
        json!(["application/other+json", yaml]),
        json!([yaml]),
    ] {
        let held = described(&pinned, &optional(patch_api(withdrawn.clone())));
        assert_held_unproposed(&held, "media-unmatched").await;
        assert_eq!(held_data(&held)["media"], MERGE, "{withdrawn}");
        let (ok, why, sent) = outcome(BindingRequest::new(held.clone(), PATCH_KEY), &input).await;
        assert!(!ok && sent.is_empty(), "{withdrawn}: {why} {sent:?}");
        assert_eq!(why, "request-media-unchosen", "{withdrawn}");
        let (ok, why, sent) = outcome(BindingRequest::new(held, PATCH_KEY), "{}").await;
        assert!(ok && sent.len() == 1, "{withdrawn}: {why} {sent:?}");
        assert_eq!(sent[0].method, "PATCH", "{withdrawn}");
        assert_eq!(sent[0].target, target, "{withdrawn}");
        assert_eq!(sent[0].body, None, "{withdrawn}");
        assert_eq!(sent[0].header("content-type"), None, "{withdrawn}");
    }
}

#[tokio::test]
async fn swagger_patch_never_repairs_to_a_different_algorithm() {
    use openbindings_openapi::KIND_20;
    let merge = "application/merge-patch+json";
    let strategic = "application/strategic-merge-patch+json";
    let initial = adopted(KIND_20, &patch_api(json!([merge])).to_string()).await;
    let key = "patchItem.api";
    let authored = edit(
        &initial,
        &[Edit::set(
            &["bindings", key, "data", "media"],
            value(&json!(merge)),
        )],
    );
    for choices in [json!([merge, strategic]), json!([strategic, merge])] {
        let api = patch_api(choices);
        let new = pulled(KIND_20, &api.to_string()).await;
        assert!(sdk::added(&new.result).is_empty());
        assert!(Offer::new(&new).data("patchItem").is_null());
        let (checked, _) = report(described(&authored, &api)).await;
        assert_eq!(entry(&checked, key)["status"], "current");
    }
    // A sole remaining algorithm is offered afresh, elected without media.
    let sole = pulled(KIND_20, &patch_api(json!([strategic])).to_string()).await;
    assert_eq!(sdk::added(&sole.result).len(), 1);
    let data = Offer::new(&sole).data("patchItem").clone();
    assert!(data.get("media").is_none(), "{data}");
    let (gone, _) = report(described(&authored, &patch_api(json!([strategic])))).await;
    let finding = entry(&gone, key);
    assert_eq!(
        finding["reasonCode"],
        "openbindings.openapi.media-unmatched"
    );
    assert!(finding.get("proposal").is_none());
}

const MERGE: &str = "application/merge-patch+json";
const STRATEGIC: &str = "application/strategic-merge-patch+json";
const JSON_PATCH: &str = "application/json-patch+json";
const PATCH_KEY: &str = "patchItem.api";

fn held_data(doc: &ConformantDocument) -> Value {
    parse(&doc.value().text())["bindings"][PATCH_KEY]["data"].clone()
}
fn with_data(doc: &ConformantDocument, member: &str, v: Value) -> ConformantDocument {
    edit(
        doc,
        &[Edit::set(
            &["bindings", PATCH_KEY, "data", member],
            value(&v),
        )],
    )
}
/// The binding is reported with an action at `/media`, nothing is proposed, and the
/// prospective document keeps it as held.
async fn assert_held_unproposed(doc: &ConformantDocument, code: &str) -> Value {
    let (checked, after) = report(doc.clone()).await;
    let row = entry(&checked, PATCH_KEY).clone();
    assert_eq!(row["status"], "unassessed", "{row}");
    assert_eq!(
        row["reasonCode"],
        format!("openbindings.openapi.{code}"),
        "{row}"
    );
    assert!(row.get("proposal").is_none(), "{row}");
    assert!(row.to_string().contains("/media"), "{row}");
    assert_eq!(after.document.value().text(), doc.value().text());
    row
}
async fn assert_current(doc: &ConformantDocument) {
    let (checked, after) = report(doc.clone()).await;
    assert_eq!(entry(&checked, PATCH_KEY)["status"], "current", "{checked}");
    assert_eq!(after.document.value().text(), doc.value().text());
}
fn refused_before_input(doc: &ConformantDocument) -> String {
    use openbindings_openapi::Preflight;
    let request = BindingRequest::new(doc.clone(), PATCH_KEY);
    match sdk::checked_preflight(&OpenApi::default(), &request).unwrap() {
        Preflight::Refused(why) => why.code().to_owned(),
        _ => panic!("every call of this binding must be refused"),
    }
}

#[tokio::test]
async fn swagger_patch_held_bindings_meet_changed_consumes_without_a_silent_choice() {
    use openbindings_openapi::KIND_20;
    let generated = adopted(KIND_20, &patch_api(json!([MERGE])).to_string()).await;
    // A sole declared type is elected without media, so pull writes none.
    assert!(held_data(&generated).get("media").is_none());
    assert_current(&generated).await;
    let expression = json!("{\"body\": payload}");
    let pinned = with_data(&generated, "media", json!(MERGE));
    let adapted = with_data(&generated, "input", expression.clone());
    let pinned_adapted = with_data(&pinned, "input", expression);
    for choices in [json!([MERGE, STRATEGIC]), json!([STRATEGIC, MERGE])] {
        let api = patch_api(choices);
        // Without media, neither a member map nor an expression takes an algorithm.
        for doc in [&generated, &adapted] {
            let held = described(doc, &api);
            let row = assert_held_unproposed(&held, "request-media-unchosen").await;
            assert!(row.to_string().contains(STRATEGIC), "{row}");
            assert_eq!(refused_before_input(&held), "request-media-unchosen");
        }
        // An explicit supported election stays current and is what is sent.
        let held = described(&pinned, &api);
        assert_current(&held).await;
        let (wire, _) = run(
            &held,
            "patchItem",
            r#"{"payload":{"gone":null}}"#,
            None,
            reply(204, None, ""),
        )
        .await;
        assert_eq!(wire.header("content-type"), Some(MERGE));
        assert_eq!(wire.text(), Some(r#"{"gone":null}"#));
        // An expression is still left for its author, never repaired or removed.
        let held = described(&pinned_adapted, &api);
        let (checked, after) = report(held.clone()).await;
        let row = entry(&checked, PATCH_KEY);
        assert_eq!(row["status"], "unassessed", "{row}");
        for code in ["request-media-unchosen", "media-unmatched"] {
            assert_ne!(row["reasonCode"], format!("openbindings.openapi.{code}"));
        }
        assert!(row.get("proposal").is_none(), "{row}");
        assert_eq!(after.document.value().text(), held.value().text());
        let (wire, _) = run(
            &held,
            "patchItem",
            r#"{"payload":{"gone":null}}"#,
            None,
            reply(204, None, ""),
        )
        .await;
        assert_eq!(wire.header("content-type"), Some(MERGE));
        assert_eq!(wire.text(), Some(r#"{"gone":null}"#));
    }
    // A withdrawn election is reported against the binding, for map and expression alike.
    let withdrawn = patch_api(json!([STRATEGIC]));
    for doc in [&pinned, &pinned_adapted] {
        let held = described(doc, &withdrawn);
        assert_held_unproposed(&held, "media-unmatched").await;
        assert_eq!(refused_before_input(&held), "media-unmatched");
    }
}

#[tokio::test]
async fn swagger_patch_operation_consumes_overrides_stay_authoritative_on_repull() {
    use openbindings_openapi::KIND_20;
    let mut api = patch_api(json!([MERGE, STRATEGIC]));
    let fresh = pulled(KIND_20, &api.to_string()).await;
    assert!(sdk::added(&fresh.result).is_empty());
    assert_eq!(
        sdk::omissions(&fresh.result)[0].2,
        "openbindings.openapi.request-media-unchosen"
    );
    let note = sdk::result_json(&fresh.result)["report"]["omitted"][0].to_string();
    assert!(
        note.contains("/media") && note.contains(STRATEGIC),
        "{note}"
    );
    let lifted = api.clone();
    api["paths"]["/items"]["patch"]["consumes"] = json!([MERGE]);
    let generated = adopted(KIND_20, &api.to_string()).await;
    assert!(held_data(&generated).get("media").is_none());
    assert_current(&generated).await;
    let (wire, _) = run(
        &generated,
        "patchItem",
        r#"{"payload":{"a":1}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.header("content-type"), Some(MERGE));
    // Lifting the override exposes the document's two algorithms.
    assert_held_unproposed(&described(&generated, &lifted), "request-media-unchosen").await;
    // A pinned election survives the lifted override and refuses another override.
    let pinned = with_data(&generated, "media", json!(MERGE));
    assert_current(&described(&pinned, &lifted)).await;
    let mut other = api.clone();
    other["paths"]["/items"]["patch"]["consumes"] = json!([STRATEGIC]);
    assert_held_unproposed(&described(&pinned, &other), "media-unmatched").await;
}

fn patch_at(path: &str, name: &str, consumes: Value) -> Value {
    let mut api = patch_api(consumes);
    let operation = api["paths"]["/items"].clone();
    api["paths"] = json!({ (path): operation });
    let parameters = &mut api["paths"][path]["patch"]["parameters"];
    parameters.as_array_mut().unwrap().insert(
        0,
        json!({"name":name,"in":"path","required":true,"type":"string"}),
    );
    api
}

#[tokio::test]
async fn swagger_patch_renames_keep_an_explicit_election_and_never_supply_one() {
    use openbindings_openapi::KIND_20;
    let initial = patch_at("/items/{id}", "id", json!([MERGE]));
    let generated = adopted(KIND_20, &initial.to_string()).await;
    let pinned = with_data(&generated, "media", json!(MERGE));
    for (path, name) in [("/items/{key}", "key"), ("/things/{id}", "id")] {
        let api = patch_at(path, name, json!([MERGE, STRATEGIC]));
        // No path repair is proposed for a binding that has no algorithm to keep.
        assert_held_unproposed(&described(&generated, &api), "request-media-unchosen").await;
        let held = described(&pinned, &api);
        let (checked, _) = report(held.clone()).await;
        let row = entry(&checked, PATCH_KEY);
        let proposed = &row["proposal"]["data"];
        assert_eq!(proposed["path"], path, "{row}");
        assert_eq!(proposed["media"], MERGE, "{row}");
        let repaired = edit(
            &held,
            &[Edit::set(&["bindings", PATCH_KEY, "data"], value(proposed))],
        );
        assert_current(&repaired).await;
        let (wire, _) = run(
            &repaired,
            "patchItem",
            r#"{"id":"7","payload":{"a":1}}"#,
            None,
            reply(204, None, ""),
        )
        .await;
        let prefix = path.split('{').next().unwrap();
        assert_eq!(wire.target, format!("https://updates.example/v2{prefix}7"));
        assert_eq!(wire.header("content-type"), Some(MERGE));
        assert_eq!(wire.text(), Some(r#"{"a":1}"#));
        // The moved target no longer declares the election: a conflict, not an absence.
        let withdrawn = patch_at(path, name, json!([STRATEGIC, JSON_PATCH]));
        let held = described(&pinned, &withdrawn);
        assert_held_unproposed(&held, "media-unmatched").await;
        assert_held_unproposed(&described(&generated, &withdrawn), "request-media-unchosen").await;
    }
}

#[tokio::test]
async fn swagger_optional_patch_body_never_takes_an_algorithm_by_order() {
    use openbindings_openapi::{KIND_20, Preflight};
    for choices in [json!([MERGE, JSON_PATCH]), json!([JSON_PATCH, MERGE])] {
        let mut api = patch_api(choices);
        api["paths"]["/items"]["patch"]["parameters"][0]["required"] = json!(false);
        let fresh = pulled(KIND_20, &api.to_string()).await;
        let offer = Offer::new(&fresh);
        // The operation stays discoverable. Its body is not offered under a guessed type.
        assert!(
            fresh.document.operation("patchItem").is_some(),
            "{}",
            offer.result
        );
        let data = offer.data("patchItem");
        assert!(data.get("media").is_none(), "{data}");
        assert!(data["input"].get("body").is_none(), "{data}");
        assert_current(&fresh.document).await;
        let (wire, _) = run(
            &fresh.document,
            "patchItem",
            "{}",
            None,
            reply(204, None, ""),
        )
        .await;
        assert_eq!(wire.method, "PATCH");
        assert_eq!(wire.body, None);
        assert_eq!(wire.header("content-type"), None);
        // An authored body slot without media is the author's to complete.
        let slotted = with_data(&fresh.document, "input", json!({"body":"payload"}));
        let row = assert_held_unproposed(&slotted, "request-media-unchosen").await;
        assert!(row.to_string().contains(MERGE) && row.to_string().contains(JSON_PATCH));
        // Preparation admits the binding; only a supplied body needs the election.
        let request = || BindingRequest::new(slotted.clone(), PATCH_KEY);
        assert!(matches!(
            sdk::checked_preflight(&OpenApi::default(), &request()).unwrap(),
            Preflight::Ready
        ));
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
        let (state, why) = sdk::diagnosed(&provider, request(), &[r#"{"payload":{"a":1}}"#]).await;
        assert!(state.is_err());
        let refusal = sdk::openapi(why.as_ref().unwrap()).refusal().unwrap();
        assert_eq!(refusal.code(), "request-media-unchosen");
        assert!(seen.borrow().is_empty());
        // An explicit election sends exactly that algorithm.
        let binding =
            json!({"method":"patch","path":"/items","media":JSON_PATCH,"input":{"body":"payload"}});
        let source = sdk::source_data(&api, None);
        let payload = json!([{"op":"remove","path":"/obsolete"}]);
        let body = json!({"payload":payload}).to_string();
        sdk::values(
            &provider,
            sdk::request(KIND_20, &source, &binding, None),
            &[&body],
        )
        .await
        .unwrap();
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].header("content-type"), Some(JSON_PATCH));
        assert_eq!(seen[0].text(), Some(payload.to_string().as_str()));
    }
}

/// The same description with each PATCH body parameter optional.
fn optional(mut api: Value) -> Value {
    for item in api["paths"].as_object_mut().unwrap().values_mut() {
        for param in item["patch"]["parameters"].as_array_mut().unwrap() {
            if param["in"] == "body" {
                param["required"] = json!(false);
            }
        }
    }
    api
}
fn with_body_slot(doc: &ConformantDocument) -> ConformantDocument {
    edit(
        doc,
        &[Edit::set(
            &["bindings", PATCH_KEY, "data", "input", "body"],
            value(&json!("payload")),
        )],
    )
}
/// A call without a body is still sent bodiless.
async fn assert_bodiless_sent(doc: &ConformantDocument, input: &str) {
    let (wire, _) = run(doc, "patchItem", input, None, reply(204, None, "")).await;
    assert_eq!(wire.method, "PATCH");
    assert_eq!(wire.body, None);
    assert_eq!(wire.header("content-type"), None);
}
/// A supplied body is refused before anything is sent.
async fn assert_body_unsent(doc: &ConformantDocument, input: &str) {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
    let request = BindingRequest::new(doc.clone(), PATCH_KEY);
    let (state, _) = sdk::diagnosed(&provider, request, &[input]).await;
    assert!(state.is_err());
    assert!(seen.borrow().is_empty());
}

#[tokio::test]
async fn swagger_optional_patch_body_keeps_a_withdrawn_election_for_its_author() {
    use openbindings_openapi::{KIND_20, Preflight};
    let api = optional(patch_api(json!([MERGE, JSON_PATCH])));
    let fresh = adopted(KIND_20, &api.to_string()).await;
    // The body is absent from the map pull wrote, present in a slot, or in an expression.
    let bare = with_data(&fresh, "media", json!(MERGE));
    let slotted = with_data(&bare, "input", json!({"body":"payload"}));
    let adapted = with_data(&bare, "input", json!("{\"body\": payload}"));
    // While the election is declared, it is exactly what is sent.
    let (wire, _) = run(
        &slotted,
        "patchItem",
        r#"{"payload":{"gone":null}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.header("content-type"), Some(MERGE));
    assert_eq!(wire.text(), Some(r#"{"gone":null}"#));
    for withdrawn in [json!([STRATEGIC]), json!([STRATEGIC, JSON_PATCH])] {
        let api = optional(patch_api(withdrawn));
        // Neither removed nor replaced by the remaining algorithm.
        for doc in [&bare, &slotted, &adapted] {
            let held = described(doc, &api);
            let row = assert_held_unproposed(&held, "media-unmatched").await;
            assert!(
                row.to_string().contains(MERGE) && row.to_string().contains(STRATEGIC),
                "{row}"
            );
            assert_eq!(held_data(&held)["media"], MERGE);
        }
        // Preparation admits the binding; only a supplied body needs a declared election.
        let held = described(&slotted, &api);
        let request = BindingRequest::new(held.clone(), PATCH_KEY);
        assert!(matches!(
            sdk::checked_preflight(&OpenApi::default(), &request).unwrap(),
            Preflight::Ready
        ));
        assert_bodiless_sent(&held, "{}").await;
        assert_body_unsent(&held, r#"{"payload":{"a":1}}"#).await;
        assert_bodiless_sent(&described(&bare, &api), "{}").await;
    }
}

#[tokio::test]
async fn swagger_optional_patch_moves_keep_a_withdrawn_election_for_its_author() {
    use openbindings_openapi::KIND_20;
    let initial = optional(patch_at("/items/{id}", "id", json!([MERGE, JSON_PATCH])));
    let generated = adopted(KIND_20, &initial.to_string()).await;
    let pinned = with_data(&generated, "media", json!(MERGE));
    let slotted = with_body_slot(&pinned);
    // A template move and a path move matched by operationId.
    for (path, name) in [("/items/{key}", "key"), ("/things/{id}", "id")] {
        // A still declared election travels with the repair.
        let api = optional(patch_at(path, name, json!([MERGE, JSON_PATCH])));
        let (checked, _) = report(described(&slotted, &api)).await;
        let row = entry(&checked, PATCH_KEY);
        assert_eq!(row["proposal"]["data"]["path"], path, "{row}");
        assert_eq!(row["proposal"]["data"]["media"], MERGE, "{row}");
        for withdrawn in [json!([STRATEGIC]), json!([STRATEGIC, JSON_PATCH])] {
            let api = optional(patch_at(path, name, withdrawn));
            for doc in [&pinned, &slotted] {
                assert_held_unproposed(&described(doc, &api), "media-unmatched").await;
            }
        }
    }
}

#[tokio::test]
async fn swagger_optional_patch_ties_and_stray_content_never_lose_an_election() {
    use openbindings_openapi::KIND_20;
    let one = "application/merge-patch+json; a=1";
    let other = "application/merge-patch+json; b=1";
    let both = "application/merge-patch+json; a=1; b=1";
    let generated = adopted(KIND_20, &optional(patch_api(json!([one]))).to_string()).await;
    let tied = with_data(
        &with_data(&generated, "media", json!(both)),
        "input",
        json!({"body":"payload"}),
    );
    let (wire, _) = run(
        &tied,
        "patchItem",
        r#"{"payload":{}}"#,
        None,
        reply(204, None, ""),
    )
    .await;
    assert_eq!(wire.header("content-type"), Some(both));
    // A second, equally specific key leaves the election no key to send under.
    let held = described(&tied, &optional(patch_api(json!([one, other]))));
    let row = assert_held_unproposed(&held, "media-unmatched").await;
    assert!(
        row.to_string().contains("several declared types alike"),
        "{row}"
    );
    assert_body_unsent(&held, r#"{"payload":{}}"#).await;
    // A stray 3.x content object is no declaration of a 2.0 body's types: it never revives
    // or replaces a withdrawn election.
    let generated = adopted(KIND_20, &optional(patch_api(json!([MERGE]))).to_string()).await;
    let pinned = with_data(
        &with_data(&generated, "media", json!(MERGE)),
        "input",
        json!({"body":"payload"}),
    );
    let mut api = optional(patch_api(json!([STRATEGIC])));
    let content = &mut api["paths"]["/items"]["patch"]["parameters"][0]["content"];
    *content = json!({ (STRATEGIC): {} });
    assert_held_unproposed(&described(&pinned, &api), "media-unmatched").await;
    api["paths"]["/items"]["patch"]["parameters"][0]["content"] = json!({ (MERGE): {} });
    let held = described(&pinned, &api);
    assert_held_unproposed(&held, "media-unmatched").await;
    assert_body_unsent(&held, r#"{"payload":{}}"#).await;
}

#[tokio::test]
async fn observe_patch_choices() {
    use openbindings_openapi::KIND_20;
    // Rows are [operation consumes, media or null, payload, sent content type or null,
    // refusal code or null, re-pull reason code or null].
    let yaml = "application/apply-patch+yaml";
    let grid = json!([
        // Unambiguous: a sole type, or an explicit election among several.
        [[MERGE], null, {"a":1}, MERGE, null, null],
        [[MERGE, STRATEGIC], MERGE, {"gone":null}, MERGE, null, null],
        [[STRATEGIC, MERGE], "APPLICATION/Merge-Patch+JSON", {"nested":{"exact":9}}, MERGE, null, null],
        [[JSON_PATCH, MERGE], JSON_PATCH, [{"op":"remove","path":"/obsolete"}], JSON_PATCH, null, null],
        // Ambiguous: no election is taken by order, and nothing is sent.
        [[MERGE, STRATEGIC], null, {"a":1}, null, "request-media-unchosen", "request-media-unchosen"],
        [[STRATEGIC, MERGE], null, {"a":1}, null, "request-media-unchosen", "request-media-unchosen"],
        // A type that is neither JSON nor text takes the Base64 of its octets.
        [[MERGE, yaml], yaml, "e30=", yaml, null, null],
        // Elections nothing can be sent under.
        [[MERGE, STRATEGIC], "application/other+json", "e30=", null, "media-unmatched", "media-unmatched"],
        [[STRATEGIC], MERGE, {"a":1}, null, "media-unmatched", "media-unmatched"]
    ]);
    for (i, row) in grid.as_array().unwrap().iter().enumerate() {
        let api = json!({"swagger":"2.0","info":{"title":"patch","version":"1"},
            "host":"legacy.example","schemes":["https"],
            "paths":{"/update":{"patch":{"operationId":"update","consumes":row[0],
            "parameters":[{"name":"body","in":"body","required":true,"schema":{}}],
            "responses":{"204":{"description":"done"}}}}}});
        let mut binding = json!({"method":"patch","path":"/update","input":{"body":"payload"}});
        if !row[1].is_null() {
            binding["media"] = row[1].clone();
        }
        let source = sdk::source_data(&api, None);
        let req = sdk::request(KIND_20, &source, &binding, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
        let (status, diag) =
            sdk::diagnosed(&provider, req, &[&json!({"payload":row[2]}).to_string()]).await;
        let why = diag
            .as_ref()
            .and_then(|d| sdk::openapi(d).refusal())
            .map(|r| r.code())
            .unwrap_or("-");
        let pull = pulled(KIND_20, &api.to_string()).await;
        let d = sdk::document(KIND_20, Some(&source), Some(&binding.to_string()));
        let (repeat, _) = report(d).await;
        let wire = seen.borrow();
        let sent = wire.first().and_then(|w| w.header("content-type"));
        assert_eq!(
            sent.map(str::to_ascii_lowercase).as_deref(),
            row[3].as_str(),
            "CASE {i}"
        );
        if let Some(code) = row[4].as_str() {
            assert_eq!(why, code, "CASE {i}");
        }
        if let Some(w) = wire.first() {
            assert!(status.is_ok(), "CASE {i}: {why}");
            assert_eq!(wire.len(), 1, "CASE {i}");
            if row[1] == yaml {
                assert_eq!(w.text(), Some("{}"), "CASE {i}");
            } else {
                assert_eq!(parse(w.text().unwrap()), row[2]);
            }
            assert_eq!(w.target, "https://legacy.example/update");
            assert_eq!(w.method, "PATCH");
        } else {
            assert!(status.is_err(), "CASE {i}");
        }
        // Pull offers a sole declared type, elected without media, and omits several.
        assert_eq!(pull.targets(), 1, "CASE {i}");
        let offered = Offer::new(&pull).data("update").clone();
        if row[0].as_array().unwrap().len() == 1 {
            assert_eq!(sdk::added(&pull.result).len(), 1, "CASE {i}");
            assert!(sdk::omissions(&pull.result).is_empty(), "CASE {i}");
            assert!(offered.get("media").is_none(), "CASE {i}: {offered}");
            assert_eq!(offered["input"]["body"], "payload", "CASE {i}: {offered}");
        } else {
            assert!(sdk::added(&pull.result).is_empty(), "CASE {i}");
            assert!(offered.is_null(), "CASE {i}: {offered}");
            assert_eq!(
                sdk::omissions(&pull.result)[0].2,
                "openbindings.openapi.request-media-unchosen",
                "CASE {i}"
            );
        }
        // Re-pull holds a binding nothing is sent under for its author and proposes no
        // election; one that is sent is never reported for its media.
        let existing = entry(&repeat, sdk::BINDING);
        if let Some(code) = row[5].as_str() {
            assert_eq!(existing["status"], "unassessed", "CASE {i}: {existing}");
            assert_eq!(
                existing["reasonCode"],
                format!("openbindings.openapi.{code}"),
                "CASE {i}: {existing}"
            );
            assert!(
                existing["proposal"]["data"]["media"].is_null(),
                "CASE {i}: {existing}"
            );
        }
        if row[3].is_null() {
            assert_ne!(existing["status"], "current", "CASE {i}: {existing}");
        } else {
            for code in ["request-media-unchosen", "media-unmatched"] {
                assert_ne!(
                    existing["reasonCode"],
                    format!("openbindings.openapi.{code}"),
                    "CASE {i}: {existing}"
                );
            }
        }
    }
}
#[tokio::test]
#[ignore = "requires the hash-checked publisher Kubernetes original in KUBE"]
async fn observe_kube_media() {
    use openbindings_openapi::KIND_20;
    let text = std::fs::read_to_string(std::env::var("KUBE").unwrap()).unwrap();
    let p = pulled(KIND_20, &text).await;
    assert_eq!(p.targets(), 944);
    assert_eq!(sdk::added(&p.result).len(), 834);
    let mut reasons = std::collections::BTreeMap::new();
    for (_, _, reason) in sdk::omissions(&p.result) {
        *reasons.entry(reason).or_insert(0) += 1;
    }
    // Every omission is a PATCH whose four declared algorithms leave the media unchosen.
    assert_eq!(reasons.values().sum::<i32>(), 110, "{reasons:?}");
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(
        reasons.get("openbindings.openapi.request-media-unchosen"),
        Some(&110),
        "{reasons:?}"
    );
    let note = sdk::result_json(&p.result)["report"]["omitted"][0].to_string();
    assert!(note.contains("/media") && note.contains(MERGE), "{note}");
}
#[tokio::test]
#[ignore = "requires the hash-checked publisher Kubernetes original in KUBE"]
async fn observe_selected_kube() {
    use openbindings_openapi::KIND_20;
    let text = std::fs::read_to_string(std::env::var("KUBE").unwrap()).unwrap();
    let source = data(&text);
    let binding = json!({"path":"/api/v1/namespaces/{namespace}/configmaps/{name}","method":"patch","media":"application/merge-patch+json","input":{"body":"payload","path":{"namespace":"namespace","name":"name"}}});
    let doc = sdk::document(KIND_20, Some(&source), Some(&binding.to_string()));
    let (checked, pull) = report(doc.clone()).await;
    assert_eq!(pull.targets(), 944);
    // The authored election is kept by the proposal, never exchanged for another algorithm.
    let row = entry(&checked, sdk::BINDING);
    assert_eq!(row["status"], "stale", "{row}");
    assert_eq!(row["proposal"]["data"]["media"], MERGE, "{row}");
    assert!(
        row["proposal"]["input"]["properties"]["payload"].is_object(),
        "{row}"
    );
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
    let req = BindingRequest::new(doc, sdk::BINDING);
    let inp = r#"{"payload":{"metadata":{"annotations":{}}},"namespace":"test","name":"local"}"#;
    let e = sdk::values(&provider, req.clone(), &[inp])
        .await
        .unwrap_err();
    assert!(sdk::base_url_offered(&sdk::challenge(&e)));
    assert!(sdk::credential_origin(&sdk::challenge(&e)["schema"]).is_none());
    let req = req.with_context(sdk::context(
        &json!({"server":{"baseUrl":"https://chosen.example"}}),
    ));
    let e = sdk::values(&provider, req, &[inp]).await.unwrap_err();
    assert_eq!(
        sdk::credential_origin(&sdk::challenge(&e)["schema"]).as_deref(),
        Some("https://chosen.example")
    );
    assert!(seen.borrow().is_empty());
}
#[tokio::test]
#[ignore = "requires the hash-checked publisher Kubernetes original in KUBE"]
async fn observe_all_kube_bindings() {
    use openbindings_openapi::KIND_20;
    let text = std::fs::read_to_string(std::env::var("KUBE").unwrap()).unwrap();
    let source = parse(&text);
    let mut doc = json!({"openbindings":"0.2.0","operations":{},"bindings":{},"sources":{"api":{"kind":KIND_20,"data":{"document":text}}}});
    for (path, path_item) in source["paths"].as_object().unwrap() {
        if path_item["patch"]["consumes"].as_array().map(Vec::len) != Some(4) {
            continue;
        }
        let key = path_item["patch"]["operationId"].as_str().unwrap();
        let mut params = json!({"name":"name"});
        if path.contains("{namespace}") {
            params["namespace"] = json!("namespace");
        }
        doc["operations"][key] = json!({});
        doc["bindings"][key] = json!({"operation":key,"source":"api","data":{"path":path,"method":"patch","media":"application/merge-patch+json","input":{"path":params,"body":"payload"}}});
    }
    assert_eq!(doc["operations"].as_object().unwrap().len(), 110);
    let (checked, p) = report(sdk::conformant(&doc.to_string())).await;
    let mut totals = std::collections::BTreeMap::new();
    for r in checked["report"]["existing"].as_array().unwrap() {
        if r["binding"].as_str().is_none() {
            continue;
        }
        *totals
            .entry((
                r["status"].as_str().unwrap_or("-"),
                r["proposal"]["data"]["media"].as_str().unwrap_or("-"),
                r["proposal"]["input"]["properties"]["payload"].is_object(),
            ))
            .or_insert(0) += 1;
    }
    assert_eq!(p.targets(), 944);
    // Each of the 110 authored elections is proposed back unchanged, and nothing else.
    assert_eq!(totals.len(), 1, "{totals:?}");
    assert_eq!(
        totals.get(&("stale", "application/merge-patch+json", true)),
        Some(&110),
        "{totals:?}"
    );
}
/// One call of `request` with `input` through a scripted transport: whether it completed,
/// its refusal code or `-`, and every request it sent.
async fn outcome(request: BindingRequest, input: &str) -> (bool, String, Vec<Wire>) {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
    let (state, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let code = why
        .as_ref()
        .and_then(|d| sdk::openapi(d).refusal())
        .map_or("-".to_owned(), |r| r.code().to_string());
    let sent = seen.borrow().clone();
    (state.is_ok(), code, sent)
}

#[tokio::test]
async fn swagger_patch_stray_content_never_elects_between_two_declared_algorithms() {
    use openbindings_openapi::KIND_20;
    /// Check what holds of one call whatever the hybrid's refusal: a refused call sends
    /// nothing and says why; a completed one sends exactly one PATCH, and only where
    /// `allowed` admits it, with that media and body, or bodiless when that is `None`.
    fn assert_safe(
        case: &str,
        call: &str,
        (ok, why, sent): &(bool, String, Vec<Wire>),
        allowed: Option<Option<(&str, &str)>>,
    ) {
        if !ok {
            assert!(sent.is_empty(), "{case} {call}: {why} {sent:?}");
            assert_ne!(why, "-", "{case} {call}");
            return;
        }
        let Some(sends) = allowed else {
            panic!("{case} {call}: dispatched without a selection: {sent:?}");
        };
        assert_eq!(sent.len(), 1, "{case} {call}: {sent:?}");
        assert_eq!(sent[0].method, "PATCH", "{case} {call}");
        match sends {
            Some((media, body)) => {
                assert_eq!(sent[0].header("content-type"), Some(media), "{case} {call}");
                assert_eq!(sent[0].text(), Some(body), "{case} {call}");
            }
            None => {
                assert_eq!(sent[0].body, None, "{case} {call}");
                assert_eq!(sent[0].header("content-type"), None, "{case} {call}");
            }
        }
    }
    let payload = r#"{"payload":{"a":1}}"#;
    let sent_body = r#"{"a":1}"#;
    let unchosen = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    let orders = [[MERGE, JSON_PATCH], [JSON_PATCH, MERGE]];
    for consumes in orders {
        // Valid Swagger with the same consumes: unchosen, and a call waits for `media`.
        let valid = patch_api(json!(consumes));
        let fresh = pulled(KIND_20, &valid.to_string()).await;
        assert!(sdk::added(&fresh.result).is_empty(), "{consumes:?}");
        assert_eq!(
            sdk::omissions(&fresh.result)[0].2,
            "openbindings.openapi.request-media-unchosen",
            "{consumes:?}"
        );
        let source = sdk::source_data(&valid, None);
        let (ok, why, sent) =
            outcome(sdk::request(KIND_20, &source, &unchosen, None), payload).await;
        assert!(!ok && sent.is_empty(), "{consumes:?}: {why} {sent:?}");
        assert_eq!(why, "request-media-unchosen", "{consumes:?}");
        for keys in orders {
            let case = format!("consumes {consumes:?}, content {keys:?}");
            let mut api = patch_api(json!(consumes));
            // A 3.x `content` object, meaningless on a Swagger body parameter, naming both.
            // It is ignored in either order, so the algorithm stays unchosen.
            api["paths"]["/items"]["patch"]["parameters"][0]["content"] =
                json!({ (keys[0]): {}, (keys[1]): {} });
            let expected = "openbindings.openapi.request-media-unchosen";
            let fresh = pulled(KIND_20, &api.to_string()).await;
            let omitted = sdk::omissions(&fresh.result);
            assert!(sdk::added(&fresh.result).is_empty(), "{case}");
            assert_eq!(omitted.len(), 1, "{case}: {omitted:?}");
            assert_eq!(omitted[0].2, expected, "{case}");
            // Required: without `media` nothing is sent; with it, exactly that algorithm
            // and body if anything, wherever content lists it.
            let source = sdk::source_data(&api, None);
            let request = |media: Option<&str>| {
                let mut binding = unchosen.clone();
                if let Some(media) = media {
                    binding["media"] = json!(media);
                }
                sdk::request(KIND_20, &source, &binding, None)
            };
            let call = outcome(request(None), payload).await;
            assert_safe(&case, "required media=None", &call, None);
            for media in [MERGE, JSON_PATCH] {
                let call = outcome(request(Some(media)), payload).await;
                let label = format!("required media={media}");
                assert_safe(&case, &label, &call, Some(Some((media, sent_body))));
            }
            // Optional: a supplied body never goes without `media`; a call without one
            // may go only bodiless, elected or not.
            let api = optional(api);
            let source = sdk::source_data(&api, None);
            let request = |media: Option<&str>| {
                let mut binding = unchosen.clone();
                if let Some(media) = media {
                    binding["media"] = json!(media);
                }
                sdk::request(KIND_20, &source, &binding, None)
            };
            let call = outcome(request(None), payload).await;
            assert_safe(&case, "optional media=None payload", &call, None);
            let call = outcome(request(None), "{}").await;
            assert_safe(&case, "optional media=None bodiless", &call, Some(None));
            let call = outcome(request(Some(MERGE)), payload).await;
            let elected = Some(Some((MERGE, sent_body)));
            assert_safe(&case, "optional media=MERGE payload", &call, elected);
            let call = outcome(request(Some(MERGE)), "{}").await;
            assert_safe(&case, "optional media=MERGE bodiless", &call, Some(None));
            // A pull either omits the operation or offers it without media or body, sent
            // only bodiless, a supplied body refused rather than sent under either key.
            let fresh = pulled(KIND_20, &api.to_string()).await;
            let offer = Offer::new(&fresh);
            let data = offer.data("patchItem");
            if data.is_null() {
                assert!(sdk::added(&fresh.result).is_empty(), "{case}");
                assert_eq!(sdk::omissions(&fresh.result).len(), 1, "{case}");
                continue;
            }
            assert_eq!(sdk::added(&fresh.result).len(), 1, "{case}");
            assert!(sdk::omissions(&fresh.result).is_empty(), "{case}");
            assert!(data.get("media").is_none(), "{case}: {data}");
            assert!(data["input"].get("body").is_none(), "{case}: {data}");
            assert_bodiless_sent(&fresh.document, "{}").await;
            assert_body_unsent(&with_body_slot(&fresh.document), payload).await;
        }
    }
}

#[tokio::test]
async fn swagger_optional_patch_body_never_sends_under_an_undeclared_media() {
    use openbindings_openapi::KIND_20;
    let payload = r#"{"payload":{"a":1}}"#;
    for consumes in [json!([MERGE, JSON_PATCH]), json!([JSON_PATCH, MERGE])] {
        let api = optional(patch_api(consumes.clone()));
        // The author supplies a media neither declared algorithm matches.
        let bare = with_data(
            &adopted(KIND_20, &api.to_string()).await,
            "media",
            json!(STRATEGIC),
        );
        let slotted = with_body_slot(&bare);
        for doc in [&bare, &slotted] {
            // Held for its author, not replaced by a declared algorithm.
            let row = assert_held_unproposed(doc, "media-unmatched").await;
            assert!(row.to_string().contains(STRATEGIC), "{consumes} {row}");
        }
        // A call without a body is still sent bodiless; a supplied body is never sent.
        assert_bodiless_sent(&bare, "{}").await;
        assert_bodiless_sent(&slotted, "{}").await;
        assert_body_unsent(&slotted, payload).await;
        // The same binding authored outright rather than adopted.
        let source = sdk::source_data(&api, None);
        let binding =
            json!({"method":"patch","path":"/items","media":STRATEGIC,"input":{"body":"payload"}});
        let request = || sdk::request(KIND_20, &source, &binding, None);
        let (ok, why, sent) = outcome(request(), payload).await;
        assert!(!ok && sent.is_empty(), "{consumes}: {why} {sent:?}");
        let (ok, why, sent) = outcome(request(), "{}").await;
        assert!(ok && sent.len() == 1, "{consumes}: {why} {sent:?}");
        assert_eq!(sent[0].body, None, "{consumes}");
        assert_eq!(sent[0].header("content-type"), None, "{consumes}");
    }
}

#[tokio::test]
async fn swagger_patch_sole_range_elects_no_algorithm() {
    use openbindings_openapi::KIND_20;
    let input = json!({"payload":{"a":1}}).to_string();
    let authored = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    let mut elected = authored.clone();
    elected["media"] = json!(MERGE);
    for (range, required) in [
        ("*/*", true),
        ("*/*", false),
        ("application/*", true),
        ("application/*", false),
    ] {
        let case = format!("{range} required={required}");
        let mut api = patch_api(json!([range]));
        api["paths"]["/items"]["patch"]["parameters"][0]["required"] = json!(required);
        let source = sdk::source_data(&api, None);
        // Without media a supplied body is refused, never sent as `application/json`.
        let (ok, why, sent) =
            outcome(sdk::request(KIND_20, &source, &authored, None), &input).await;
        assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
        if required {
            assert_eq!(why, "request-media-unchosen", "{case}");
        }
        // Re-pull holds it for its author's election and proposes none.
        let doc = sdk::document(KIND_20, Some(&source), Some(&authored.to_string()));
        let (checked, _) = report(doc).await;
        let row = entry(&checked, sdk::BINDING);
        assert_eq!(row["status"], "unassessed", "{case}: {row}");
        assert_eq!(
            row["reasonCode"], "openbindings.openapi.request-media-unchosen",
            "{case}: {row}"
        );
        assert!(row["proposal"]["data"]["media"].is_null(), "{case}: {row}");
        // An explicit merge-patch election is exactly what is sent, and re-pull keeps it.
        let (ok, why, sent) = outcome(sdk::request(KIND_20, &source, &elected, None), &input).await;
        assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
        assert_eq!(sent[0].header("content-type"), Some(MERGE), "{case}");
        assert_eq!(sent[0].text(), Some(r#"{"a":1}"#), "{case}");
        let doc = sdk::document(KIND_20, Some(&source), Some(&elected.to_string()));
        let (_, after) = report(doc).await;
        let held = parse(&after.document.value().text());
        assert_eq!(
            held["bindings"][sdk::BINDING]["data"]["media"],
            MERGE,
            "{case}"
        );
        // The range itself is no binding's media: nothing is sent, and re-pull supplies
        // no algorithm in its place.
        let mut ranged = authored.clone();
        ranged["media"] = json!(range);
        let (ok, why, sent) = outcome(sdk::request(KIND_20, &source, &ranged, None), &input).await;
        assert!(
            !ok && sent.is_empty(),
            "{case} media={range}: {why} {sent:?}"
        );
        let doc = sdk::document(KIND_20, Some(&source), Some(&ranged.to_string()));
        let (checked, _) = report(doc).await;
        let row = entry(&checked, sdk::BINDING);
        let proposed = &row["proposal"]["data"]["media"];
        assert!(
            proposed.is_null() || *proposed == range,
            "{case} media={range}: {row}"
        );
        // Pull omits a required body for want of an election.
        let fresh = pulled(KIND_20, &api.to_string()).await;
        if required {
            assert!(sdk::added(&fresh.result).is_empty(), "{case}");
            assert_eq!(
                sdk::omissions(&fresh.result)[0].2,
                "openbindings.openapi.request-media-unchosen",
                "{case}"
            );
            continue;
        }
        // An optional one is offered without media or body, still sent bodiless, and a
        // supplied body is refused rather than sent under a guessed algorithm.
        let offer = Offer::new(&fresh);
        let data = offer.data("patchItem");
        assert!(data.get("media").is_none(), "{case}: {data}");
        assert!(data["input"].get("body").is_none(), "{case}: {data}");
        assert_bodiless_sent(&fresh.document, "{}").await;
        assert_body_unsent(&with_body_slot(&fresh.document), &input).await;
        // Without a slot, a supplied payload is never sent as a body either.
        let request = BindingRequest::new(fresh.document.clone(), PATCH_KEY);
        let (_, why, sent) = outcome(request, &input).await;
        assert!(sent.len() <= 1, "{case}: {why} {sent:?}");
        assert!(sent.iter().all(|w| w.body.is_none()), "{case}: {sent:?}");
        // Its author's election is held on re-pull and sent as elected.
        let pinned = with_body_slot(&with_data(&fresh.document, "media", json!(MERGE)));
        let (_, after) = report(pinned.clone()).await;
        assert_eq!(held_data(&after.document)["media"], MERGE, "{case}");
        let (ok, why, sent) = outcome(BindingRequest::new(pinned, PATCH_KEY), &input).await;
        assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
        assert_eq!(sent[0].header("content-type"), Some(MERGE), "{case}");
    }
    // Under a sole `application/*` an election is matched as under `*/*`. The one raw path
    // checked is XML: the binding's Base64 octets are sent as they are under its label, for
    // no schema here says how XML is encoded; an optional body is omitted alike; and re-pull
    // holds the election under either range.
    let xml = "application/xml";
    let raw = json!({"payload": "PHgvPg=="}).to_string();
    let text = json!({"payload": "plain text"}).to_string();
    for required in [true, false] {
        let mut observed = Vec::new();
        for range in ["*/*", "application/*"] {
            let case = format!("{range} required={required}");
            let mut api = patch_api(json!([range]));
            api["paths"]["/items"]["patch"]["parameters"][0]["required"] = json!(required);
            let source = sdk::source_data(&api, None);
            let mut binding = authored.clone();
            binding["media"] = json!(xml);
            let mut inputs = vec![raw.as_str()];
            if !required {
                inputs.push("{}");
            }
            let mut wires = Vec::new();
            for input in inputs {
                let (ok, why, sent) =
                    outcome(sdk::request(KIND_20, &source, &binding, None), input).await;
                assert!(ok && sent.len() == 1, "{case} {input}: {why} {sent:?}");
                assert_eq!(sent[0].method, "PATCH", "{case} {input}");
                wires.push((
                    sent[0].header("content-type").map(str::to_owned),
                    sent[0].body.clone(),
                ));
            }
            assert_eq!(
                wires[0],
                (Some(xml.to_owned()), Some(b"<x/>".to_vec())),
                "{case}"
            );
            if !required {
                assert_eq!(wires[1].1, None, "{case}");
            }
            let doc = sdk::document(KIND_20, Some(&source), Some(&binding.to_string()));
            let (checked, after) = report(doc).await;
            let row = entry(&checked, sdk::BINDING);
            let held = parse(&after.document.value().text());
            assert_eq!(
                held["bindings"][sdk::BINDING]["data"]["media"],
                xml,
                "{case}: {row}"
            );
            observed.push((wires, row["status"].clone(), row["reasonCode"].clone()));
            if range == "*/*" {
                continue;
            }
            // A type outside `application/*`, UTF-8 text included, matches nothing there,
            // and a range is no binding's media; nothing reaches the wire.
            for (media, input, refusal) in [
                (
                    "text/plain; charset=utf-8",
                    &text,
                    required.then_some("media-unmatched"),
                ),
                ("application/*", &raw, None),
                ("*/*", &raw, None),
            ] {
                let case = format!("{case} media={media}");
                let mut binding = authored.clone();
                binding["media"] = json!(media);
                let (ok, why, sent) =
                    outcome(sdk::request(KIND_20, &source, &binding, None), input).await;
                assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
                if let Some(refusal) = refusal {
                    assert_eq!(why, refusal, "{case}");
                }
            }
        }
        assert_eq!(observed[0], observed[1], "required={required}");
    }
    // Under another method the range goes as `application/json` or as elected. One with a
    // parameter chooses nothing, and a type without that parameter is outside it.
    let put = |consumes: Value| {
        let mut api = patch_api(consumes);
        let item = api["paths"]["/items"].as_object_mut().unwrap();
        let operation = item.remove("patch").unwrap();
        item.insert("put".into(), operation);
        api
    };
    for (consumes, media, expected) in [
        ("application/*", None, Ok("application/json")),
        ("application/*", Some(MERGE), Ok(MERGE)),
        ("application/*; v=1", None, Err("request-media-unchosen")),
        ("application/*; v=1", Some(MERGE), Err("media-unmatched")),
    ] {
        let case = format!("PUT {consumes} {media:?}");
        let source = sdk::source_data(&put(json!([consumes])), None);
        let mut binding = json!({"method":"put","path":"/items","input":{"body":"payload"}});
        if let Some(media) = media {
            binding["media"] = json!(media);
        }
        let (ok, why, sent) = outcome(sdk::request(KIND_20, &source, &binding, None), &input).await;
        match expected {
            Ok(media) => {
                assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
                assert_eq!(sent[0].header("content-type"), Some(media), "{case}");
            }
            Err(code) => {
                assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
                assert_eq!(why, code, "{case}");
            }
        }
    }
    // Beside a range a PATCH's algorithm still waits for the binding's media, and an election
    // the declaration admits is sent as written.
    for (consumes, admitted) in [
        (json!(["application/*; v=1"]), false),
        (json!([MERGE, "*/*"]), true),
        (json!(["*/*", MERGE]), true),
    ] {
        for (api, offered) in [
            (patch_api(consumes.clone()), 0),
            (optional(patch_api(consumes.clone())), 1),
        ] {
            let fresh = pulled(KIND_20, &api.to_string()).await;
            assert_eq!(sdk::added(&fresh.result).len(), offered, "{consumes}");
            let source = sdk::source_data(&api, None);
            let request = |binding| sdk::request(KIND_20, &source, binding, None);
            let (ok, why, sent) = outcome(request(&authored), &input).await;
            assert!(!ok && sent.is_empty(), "{consumes}: {why} {sent:?}");
            assert_eq!(why, "request-media-unchosen", "{consumes}");
            let (ok, why, sent) = outcome(request(&elected), &input).await;
            assert_eq!(ok, admitted, "{consumes}: {why}");
            assert_eq!(sent.len(), usize::from(admitted), "{consumes}: {why}");
            if let Some(sent) = sent.first() {
                assert_eq!(sent.header("content-type"), Some(MERGE), "{consumes}");
            }
        }
    }
}

#[tokio::test]
async fn observed_patch_range_codecs() {
    use openbindings_openapi::KIND_20;
    /// Check what must hold of one call whatever the outcome: at most one request, never a
    /// wildcard on the wire, bodiless when the input is absent, and any body sent under a
    /// concrete type inside the declared range.
    fn observe(case: &str, range: &str, absent: bool, (_, _, sent): &(bool, String, Vec<Wire>)) {
        let wire = sent.first();
        let media = wire.and_then(|w| w.header("content-type"));
        let body = wire
            .and_then(|w| w.body.as_deref())
            .map(String::from_utf8_lossy);
        assert!(sent.len() <= 1, "{case}: {sent:?}");
        if let Some(media) = media {
            assert!(!media.contains('*'), "{case}: {media}");
        }
        if absent {
            assert!(body.is_none(), "{case}: {body:?}");
        }
        if body.is_some() {
            let essence = media
                .unwrap_or_default()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let inside = match range {
                "*/*" => essence
                    .split_once('/')
                    .is_some_and(|(t, s)| !t.is_empty() && !s.is_empty()),
                _ => essence
                    .strip_prefix("application/")
                    .is_some_and(|s| !s.is_empty()),
            };
            assert!(inside, "{case}: {media:?} outside {range}");
        }
    }
    for range in ["*/*", "application/*"] {
        let codecs = [
            (MERGE, json!({"a":1})),
            ("application/xml", json!("PHgvPg==")),
            ("text/plain", json!("plain text")),
            ("application/json; charset=iso-8859-1", json!({"a":1})),
            (range, json!({"a":1})),
        ];
        for required in [true, false] {
            let mut api = patch_api(json!([range]));
            api["paths"]["/items"]["patch"]["parameters"][0]["required"] = json!(required);
            let source = sdk::source_data(&api, None);
            for (media, payload) in &codecs {
                let binding = json!({"method":"patch","path":"/items",
                    "input":{"body":"payload"},"media":media});
                let mut inputs = vec![(false, json!({"payload": payload}).to_string())];
                if !required {
                    inputs.push((true, "{}".to_owned()));
                }
                for (absent, input) in inputs {
                    let case = format!(
                        "{range} required={required} media={media} input={}",
                        if absent { "absent" } else { "present" }
                    );
                    let call =
                        outcome(sdk::request(KIND_20, &source, &binding, None), &input).await;
                    observe(&case, range, absent, &call);
                    let (ok, why, sent) = &call;
                    // A declared algorithm and raw XML are sent exactly as elected; the range
                    // itself, and text outside `application/*`, never reach the wire.
                    let sends: Option<&[u8]> = match *media {
                        MERGE => Some(&br#"{"a":1}"#[..]),
                        "application/xml" => Some(&b"<x/>"[..]),
                        _ => None,
                    };
                    if let Some(bytes) = sends {
                        assert!(*ok && sent.len() == 1, "{case}: {why} {sent:?}");
                        assert_eq!(sent[0].method, "PATCH", "{case}");
                        if absent {
                            assert_eq!(sent[0].body, None, "{case}");
                        } else {
                            assert_eq!(sent[0].header("content-type"), Some(*media), "{case}");
                            assert_eq!(sent[0].body.as_deref(), Some(bytes), "{case}");
                        }
                    }
                    let unmatched =
                        *media == range || (range == "application/*" && *media == "text/plain");
                    if unmatched && !absent {
                        assert!(!*ok && sent.is_empty(), "{case}: {why} {sent:?}");
                    }
                }
            }
        }
    }
}

/// The 3.x kinds, each with a version it reads.
const EDITIONS: [(&str, &str); 3] = [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.0")];

/// A 3.x PATCH of `/items` whose request body declares `content`.
fn openapi_patch(version: &str, content: Value, required: bool) -> Value {
    json!({"openapi":version,"info":{"title":"Patches","version":"1"},
    "servers":[{"url":"https://updates.example/v2"}],
    "paths":{"/items":{"patch":{"operationId":"patchItem",
        "requestBody":{"required":required,"content":content},
        "responses":{"204":{"description":"done"}}}}},
    "components":{"schemas":{"Operations":{"type":"array"}}}})
}

#[tokio::test]
async fn openapi_patch_formats_left_open_need_the_authors_media() {
    let operations = json!([{"op":"remove","path":"/a"}]);
    let array = || json!({"schema":{"type":"array"}});
    let object = || json!({"schema":{"type":"object"}});
    // Each declaration leaves the format open, with an election it admits.
    let open = [
        (json!({(JSON_PATCH): array(), "text/plain": {}}), JSON_PATCH),
        (json!({"text/plain": {}, (JSON_PATCH): array()}), JSON_PATCH),
        (
            json!({(JSON_PATCH): array(), (MERGE): object()}),
            JSON_PATCH,
        ),
        (
            json!({(MERGE): object(), (JSON_PATCH): array()}),
            JSON_PATCH,
        ),
        (json!({"*/*": {}}), JSON_PATCH),
        (json!({"application/*": {}}), JSON_PATCH),
        // A range beside a format admits another, sent under the range.
        (json!({(JSON_PATCH): array(), "*/*": {}}), MERGE),
        // JSON aliases with distinct schemas are two formats.
        (
            json!({"application/json": object(), "text/json": array()}),
            "text/json",
        ),
        // An alternative this implementation cannot send still leaves the choice open.
        (
            json!({(JSON_PATCH): array(), "multipart/mixed": {}}),
            JSON_PATCH,
        ),
        (
            json!({(JSON_PATCH): array(), "application/x*y": {}}),
            JSON_PATCH,
        ),
    ];
    let unelected = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    for (kind, version) in EDITIONS {
        for (content, elected) in &open {
            for required in [true, false] {
                let case = format!("{version} {content} required={required}");
                let api = openapi_patch(version, content.clone(), required);
                let source = sdk::source_data(&api, None);
                let payload = if *elected == MERGE {
                    json!({"a":1})
                } else {
                    operations.clone()
                };
                let input = json!({ "payload": payload }).to_string();
                let mut chosen = unelected.clone();
                chosen["media"] = json!(elected);
                // Without media a supplied body is never sent under a guessed format.
                let request = sdk::request(kind, &source, &unelected, None);
                let (ok, why, sent) = outcome(request, &input).await;
                assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
                assert_eq!(why, "request-media-unchosen", "{case}");
                // The author's election is exactly what is sent.
                let request = sdk::request(kind, &source, &chosen, None);
                let (ok, why, sent) = outcome(request, &input).await;
                assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
                assert_eq!(sent[0].method, "PATCH", "{case}");
                assert_eq!(sent[0].target, "https://updates.example/v2/items", "{case}");
                assert_eq!(sent[0].header("content-type"), Some(*elected), "{case}");
                assert_eq!(sent[0].text(), Some(payload.to_string().as_str()), "{case}");
                let fresh = pulled(kind, &api.to_string()).await;
                let request = sdk::request(kind, &source, &unelected, None);
                let (ok, why, sent) = outcome(request, "{}").await;
                if required {
                    // Before input, and a pull reports the target for want of an election.
                    assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
                    assert_eq!(why, "request-media-unchosen", "{case}");
                    assert!(sdk::added(&fresh.result).is_empty(), "{case}");
                    assert_eq!(
                        sdk::omissions(&fresh.result)[0].2,
                        "openbindings.openapi.request-media-unchosen",
                        "{case}"
                    );
                    let result = sdk::result_json(&fresh.result);
                    let note = result["report"]["omitted"][0].to_string();
                    assert!(
                        note.contains("/media") && note.contains("PATCH"),
                        "{case}: {note}"
                    );
                    continue;
                }
                // An optional body left out goes without content or Content-Type.
                assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
                assert_eq!(sent[0].body, None, "{case}");
                assert_eq!(sent[0].header("content-type"), None, "{case}");
                // A pull offers the target without the body and says why, writing no media.
                let offer = Offer::new(&fresh);
                assert!(fresh.document.operation("patchItem").is_some(), "{case}");
                let data = offer.data("patchItem");
                assert!(data.get("media").is_none(), "{case}: {data}");
                assert!(data["input"].get("body").is_none(), "{case}: {data}");
                let said = offer.loss_entries("patchItem").iter().any(|loss| {
                    loss["reasonCode"] == "openbindings.openapi.request-body-not-sendable"
                        && loss.to_string().contains("PATCH")
                });
                assert!(said, "{case}: {}", offer.result);
                assert_bodiless_sent(&fresh.document, "{}").await;
                // A body slot without media is the author's to complete.
                let slotted = with_data(&fresh.document, "input", json!({"body":"payload"}));
                assert_held_unproposed(&slotted, "request-media-unchosen").await;
                assert_body_unsent(&slotted, &input).await;
            }
        }
    }
}

#[tokio::test]
async fn openapi_patch_aliases_of_one_schema_send_application_json_without_media() {
    let shared = || json!({"schema":{"$ref":"#/components/schemas/Operations"}});
    let input = json!({"payload":[{"op":"remove","path":"/a"}]}).to_string();
    for (kind, version) in EDITIONS {
        for (content, sent_as) in [
            (
                json!({"application/json": shared(), "text/json": shared()}),
                "application/json",
            ),
            (
                json!({"text/json": shared(), "application/json": shared()}),
                "application/json",
            ),
            // The same schema written differently, and `charset=utf-8`, which JSON always is.
            (
                json!({"text/json": {"schema": {"type":"array","title":"Ops"}},
                    "application/json; charset=utf-8": {"schema": {"title":"Ops","type":"array"}}}),
                "application/json; charset=utf-8",
            ),
            (json!({(MERGE): {"schema": {"type":"object"}}}), MERGE),
        ] {
            for required in [true, false] {
                let case = format!("{version} {content} required={required}");
                let api = openapi_patch(version, content.clone(), required);
                let fresh = pulled(kind, &api.to_string()).await;
                assert_eq!(sdk::added(&fresh.result).len(), 1, "{case}");
                let data = Offer::new(&fresh).data("patchItem").clone();
                assert!(data.get("media").is_none(), "{case}: {data}");
                let body = if sent_as == MERGE {
                    r#"{"payload":{"a":1}}"#
                } else {
                    input.as_str()
                };
                let answer = reply(204, None, "");
                let (wire, _) = run(&fresh.document, "patchItem", body, None, answer).await;
                assert_eq!(wire.method, "PATCH", "{case}");
                assert_eq!(wire.header("content-type"), Some(sent_as), "{case}");
                assert_current(&fresh.document).await;
            }
        }
        // A patch document type is as open under another method (OA31-033).
        let mut post = openapi_patch(version, json!({(JSON_PATCH): {}, "text/plain": {}}), true);
        let item = post["paths"]["/items"].as_object_mut().unwrap();
        let operation = item.remove("patch").unwrap();
        item.insert("post".into(), operation);
        let binding = json!({"method":"post","path":"/items","input":{"body":"payload"}});
        let request = sdk::request(kind, &sdk::source_data(&post, None), &binding, None);
        let (ok, why, sent) = outcome(request, &input).await;
        assert!(!ok && sent.is_empty(), "{version} POST: {why} {sent:?}");
    }
}

#[tokio::test]
async fn openapi_patch_refresh_keeps_an_election_and_never_supplies_one() {
    let input = json!({"payload":{"a":1}}).to_string();
    for (kind, version) in EDITIONS {
        for required in [true, false] {
            let api = |content: Value| openapi_patch(version, content, required);
            // A sole declared format is elected without media, so pull writes none.
            let generated = adopted(kind, &api(json!({(MERGE): {}})).to_string()).await;
            assert!(held_data(&generated).get("media").is_none(), "{version}");
            let slot = json!({"body":"payload"});
            let elected = with_data(&generated, "media", json!(MERGE));
            let pinned = with_data(&elected, "input", slot.clone());
            let bare = with_data(&generated, "input", slot);
            for content in [
                json!({(MERGE): {}, (JSON_PATCH): {}}),
                json!({(JSON_PATCH): {}, (MERGE): {}}),
                json!({"*/*": {}}),
                json!({(JSON_PATCH): {}, "*/*": {}}),
            ] {
                let case = format!("{version} {content} required={required}");
                // A still declared election stays, and is exactly what is sent.
                let held = described(&pinned, &api(content.clone()));
                assert_current(&held).await;
                let (ok, why, sent) = outcome(BindingRequest::new(held, PATCH_KEY), &input).await;
                assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
                assert_eq!(sent[0].header("content-type"), Some(MERGE), "{case}");
                assert_eq!(sent[0].text(), Some(r#"{"a":1}"#), "{case}");
                // A binding without one is never given pull's choice.
                let held = described(&bare, &api(content));
                assert_held_unproposed(&held, "request-media-unchosen").await;
                assert!(held_data(&held).get("media").is_none(), "{case}");
                assert_body_unsent(&held, &input).await;
            }
            // A withdrawn election is reported for its author, neither removed nor exchanged.
            for withdrawn in [
                json!({(STRATEGIC): {}}),
                json!({(STRATEGIC): {}, (JSON_PATCH): {}}),
            ] {
                let case = format!("{version} {withdrawn} required={required}");
                let held = described(&pinned, &api(withdrawn));
                let row = assert_held_unproposed(&held, "media-unmatched").await;
                assert!(row.to_string().contains(MERGE), "{case}: {row}");
                assert_eq!(held_data(&held)["media"], MERGE, "{case}");
                assert_body_unsent(&held, &input).await;
                if !required {
                    assert_bodiless_sent(&held, "{}").await;
                }
            }
        }
    }
}

#[tokio::test]
async fn openapi_patch_under_a_sole_malformed_key_needs_media_only_for_a_body() {
    let input = json!({"payload":{"a":1}}).to_string();
    let unelected = json!({"method":"patch","path":"/items","input":{"body":"payload"}});
    let mut elected = unelected.clone();
    elected["media"] = json!(MERGE);
    for (kind, version) in EDITIONS {
        for required in [true, false] {
            let case = format!("{version} required={required}");
            let api = openapi_patch(version, json!({"json": {}}), required);
            let source = sdk::source_data(&api, None);
            // Without media a supplied body is never sent.
            let request = sdk::request(kind, &source, &unelected, None);
            let (ok, why, sent) = outcome(request, &input).await;
            assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
            assert_eq!(why, "request-media-unchosen", "{case}");
            // An explicit valid media is exactly what is sent.
            let request = sdk::request(kind, &source, &elected, None);
            let (ok, why, sent) = outcome(request, &input).await;
            assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
            assert_eq!(sent[0].method, "PATCH", "{case}");
            assert_eq!(sent[0].header("content-type"), Some(MERGE), "{case}");
            assert_eq!(sent[0].text(), Some(r#"{"a":1}"#), "{case}");
            let request = sdk::request(kind, &source, &unelected, None);
            let (ok, why, sent) = outcome(request, "{}").await;
            let fresh = pulled(kind, &api.to_string()).await;
            if required {
                // Before input, and a pull omits the target for want of media.
                assert!(!ok && sent.is_empty(), "{case}: {why} {sent:?}");
                assert_eq!(why, "request-media-unchosen", "{case}");
                assert!(sdk::added(&fresh.result).is_empty(), "{case}");
                assert_eq!(
                    sdk::omissions(&fresh.result)[0].2,
                    "openbindings.openapi.request-media-unchosen",
                    "{case}"
                );
                continue;
            }
            // An optional body left out goes without content or Content-Type.
            assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
            assert_eq!(sent[0].body, None, "{case}");
            assert_eq!(sent[0].header("content-type"), None, "{case}");
            // A pull offers the target without the body and says why, writing no media.
            let offer = Offer::new(&fresh);
            assert!(fresh.document.operation("patchItem").is_some(), "{case}");
            let data = offer.data("patchItem");
            assert!(data.get("media").is_none(), "{case}: {data}");
            assert!(data["input"].get("body").is_none(), "{case}: {data}");
            let said = offer.loss_entries("patchItem").iter().any(|loss| {
                loss["reasonCode"] == "openbindings.openapi.request-body-not-sendable"
                    && loss.to_string().contains("malformed")
            });
            assert!(said, "{case}: {}", offer.result);
            assert_current(&fresh.document).await;
            assert_bodiless_sent(&fresh.document, "{}").await;
            // A body slot without media is the author's to complete.
            let slotted = with_data(&fresh.document, "input", json!({"body":"payload"}));
            assert_held_unproposed(&slotted, "request-media-unchosen").await;
            assert!(held_data(&slotted).get("media").is_none(), "{case}");
            assert_body_unsent(&slotted, &input).await;
            assert_bodiless_sent(&slotted, "{}").await;
            // An explicit election realizes the body the pull left out. Refresh proposes only
            // the input that body adds, keeps the binding data as written and still reports
            // the malformed key.
            let pinned = with_data(&slotted, "media", json!(MERGE));
            let (checked, after) = report(pinned.clone()).await;
            let row = entry(&checked, PATCH_KEY);
            assert_eq!(row["status"], "stale", "{case}: {row}");
            assert_eq!(row["change"], "dangerous", "{case}: {row}");
            assert_eq!(
                row["message"], "The operation's input adds \"/properties/payload\".",
                "{case}: {row}"
            );
            assert_eq!(
                row["proposal"],
                json!({"input": {"type":"object","properties":{"payload":{}},
                    "additionalProperties":false}}),
                "{case}: {row}"
            );
            assert_eq!(held_data(&after.document), held_data(&pinned), "{case}");
            assert_eq!(held_data(&pinned)["media"], MERGE, "{case}");
            assert!(
                checked.to_string().contains("content-key-ignored"),
                "{case}: {checked}"
            );
            // With that input taken the election is current and is what is sent.
            let taken = edit(
                &pinned,
                &[Edit::set(
                    &["operations", "patchItem", "input"],
                    value(&row["proposal"]["input"]),
                )],
            );
            assert_current(&taken).await;
            let request = BindingRequest::new(taken.clone(), PATCH_KEY);
            let (ok, why, sent) = outcome(request, &input).await;
            assert!(ok && sent.len() == 1, "{case}: {why} {sent:?}");
            assert_eq!(sent[0].header("content-type"), Some(MERGE), "{case}");
            assert_eq!(sent[0].text(), Some(r#"{"a":1}"#), "{case}");
            assert_bodiless_sent(&taken, "{}").await;
        }
        // Another method keeps its refusal before input, with or without a body.
        let mut post = openapi_patch(version, json!({"json": {}}), false);
        let item = post["paths"]["/items"].as_object_mut().unwrap();
        let operation = item.remove("patch").unwrap();
        item.insert("post".into(), operation);
        let binding = json!({"method":"post","path":"/items","input":{"body":"payload"}});
        let source = sdk::source_data(&post, None);
        for body in ["{}", input.as_str()] {
            let request = sdk::request(kind, &source, &binding, None);
            let (ok, why, sent) = outcome(request, body).await;
            assert!(
                !ok && sent.is_empty(),
                "{version} POST {body}: {why} {sent:?}"
            );
            assert_eq!(why, "request-media-unchosen", "{version} POST {body}");
        }
    }
}

#[tokio::test]
async fn a_directional_property_is_the_same_after_a_long_chain_of_references() {
    let mut failures = Vec::new();
    for (kind, edition) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let mut components = serde_json_compat::Map::new();
        let mut paths = serde_json_compat::Map::new();
        let mut cases = Vec::new();
        for (label, terminal) in [
            ("read", json!({"type":"integer","readOnly":true})),
            ("write", json!({"type":"integer","writeOnly":true})),
            ("ordinary", json!({"type":"integer"})),
        ] {
            let mut property = terminal;
            for depth in 0..=40 {
                let name = format!("{label}{depth}");
                if matches!(depth, 0 | 1 | 31 | 32 | 33 | 40) {
                    let schema = json!({"type":"object","properties":{"id":property,"text":{"type":"string"}},"required":["id","text"]});
                    paths.insert(format!("/{name}"), json!({"post":{"operationId":name,
                        "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                        "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}));
                    cases.push((name, label));
                }
                let key = format!("{label}At{depth}");
                components.insert(key.clone(), property);
                property = json!({"$ref":format!("#/components/schemas/{key}")});
            }
        }
        let source = json!({"openapi":edition,"info":{"title":"Chain","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":paths,
            "components":{"schemas":components}});
        let result = sdk::pull_new(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&source, Some("https://example.test/openapi.json")),
        )
        .await
        .ok()
        .unwrap();
        let offer = Offer::new(&result);
        for (name, label) in cases {
            let op = offer.operation(&name);
            for (side, schema, optional) in [
                (
                    "input",
                    &op["input"]["properties"]["payload"],
                    label == "read",
                ),
                ("output", &op["output"], label == "write"),
            ] {
                let expected = if optional {
                    json!(["text"])
                } else {
                    json!(["id", "text"])
                };
                if schema["required"] != expected {
                    failures.push(format!("{edition} {name} {side} {}", schema["required"]));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn aliases_do_not_turn_a_fixed_query_value_into_a_caller_choice() {
    let mut problems = Vec::new();
    for (kind, edition) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let mut paths = serde_json_compat::Map::new();
        let mut components = serde_json_compat::Map::new();
        let mut cases = Vec::new();
        for (label, mut choice, required, fixed) in [
            (
                "fixed",
                json!({"type":"string","enum":["blue"]}),
                true,
                true,
            ),
            (
                "optional",
                json!({"type":"string","enum":["blue"]}),
                false,
                false,
            ),
            (
                "variable",
                json!({"type":"string","enum":["blue","gold"]}),
                true,
                false,
            ),
        ] {
            for depth in 0..=40 {
                if matches!(depth, 0 | 1 | 31 | 32 | 33 | 40) {
                    let name = format!("{label}{depth}");
                    paths.insert(format!("/{name}"),json!({"get":{"operationId":name,
                        "parameters":[{"in":"query","name":"mode","required":required,"schema":choice}],
                        "responses":{"200":{"description":"ok"}}}}));
                    cases.push((name, fixed));
                }
                let key = format!("{label}Alias{depth}");
                components.insert(key.clone(), choice);
                choice = json!({"$ref":format!("#/components/schemas/{key}")});
            }
        }
        let description = json!({"openapi":edition,"info":{"title":"Modes","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":paths,
            "components":{"schemas":components}});
        let result = sdk::pull_new(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&description, Some("https://example.test/openapi.json")),
        )
        .await
        .ok()
        .unwrap();
        let offer = Offer::new(&result);
        for (name, fixed) in cases {
            let slot = &offer.data(&name)["input"]["query"]["mode"];
            let caller = offer.operation(&name)["input"]["properties"]
                .get("mode")
                .is_some();
            let reported = offer
                .losses(&name)
                .iter()
                .any(|s| s.ends_with("parameter-bound-as-constant"));
            if (slot == &json!({"const":"blue"})) != fixed || caller == fixed || reported != fixed {
                problems.push(format!(
                    "{edition} {name} {slot} caller={caller} reported={reported}"
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn with_aliases(mut schema: Value, depth: usize) -> (Value, Value) {
    let mut aliases = json!({});
    for index in 0..depth {
        let name = format!("Item{index}");
        aliases[&name] = schema;
        schema = json!({"$ref":format!("#/components/schemas/{name}")});
    }
    (schema, aliases)
}

#[tokio::test]
async fn references_preserve_required_whole_query_media_choices() {
    let mut failures = Vec::new();
    for depth in [0, 1, 31, 32, 33, 40] {
        for (required, member, media) in [
            (true, true, "text/*"),
            (false, true, "text/*"),
            (true, false, "text/*"),
            (true, true, "text/plain"),
        ] {
            let mut terminal = json!({"type":"object","properties":{"area":{"type":"string"}}});
            if member {
                terminal["required"] = json!(["area"]);
            }
            let (schema, aliases) = with_aliases(terminal, depth);
            let api = json!({"openapi":"3.2.1","info":{"title":"Lookup","version":"1"},
                "servers":[{"url":"https://example.test"}],"components":{"schemas":aliases},
                "paths":{"/work":{"get":{"operationId":"work","parameters":[{
                    "in":"querystring","name":"filter","required":required,
                    "content":{"application/x-www-form-urlencoded":{"encoding":{"area":{"contentType":media}},"schema":schema}}
                }],"responses":{"204":{"description":"done"}}}}}});
            let result = sdk::result_json(
                &sdk::pulled(&OpenApi::default(), KIND_32, &sdk::source_data(&api, None)).await,
            );
            let offered = result["additions"]["bindings"]["work.api"].is_object();
            let needs_choice = media == "text/*";
            if offered == (required && member && needs_choice)
                || result["report"]
                    .to_string()
                    .contains("/querystringPartMedia/area")
                    != needs_choice
            {
                failures.push(format!("{depth} {required} {member} {media} {result}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn describe_only_actual_text_constraints_through_references() {
    let mut failures = Vec::new();
    for depth in [0, 1, 31, 32, 33, 40] {
        for restricted in [false, true] {
            let mut terminal = json!({"type":"string"});
            if restricted {
                terminal["minLength"] = json!(1);
            }
            let (schema, aliases) = with_aliases(terminal, depth);
            let content = json!({"text/plain":{"schema":schema}});
            let api = json!({"openapi":"3.0.4","info":{"title":"Text","version":"1"},
                "servers":[{"url":"https://example.test"}],"components":{"schemas":aliases},
                "paths":{"/work":{"post":{"operationId":"work","requestBody":{"required":true,"content":content},
                "responses":{"200":{"description":"done","content":content}}}}}});
            let result = sdk::result_json(
                &sdk::pulled(&OpenApi::default(), KIND_30, &sdk::source_data(&api, None)).await,
            );
            let losses = result["report"]["added"][0]["lossy"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let operation = &result["additions"]["operations"]["work"];
            let pointer = if depth == 0 {
                "/paths/~1work/post/requestBody/content/text~1plain/schema/minLength"
            } else {
                "/components/schemas/Item0/minLength"
            };
            if operation["input"]["properties"]["payload"]["type"] != "string"
                || operation["output"]["type"] != "string"
                || losses.len() != if restricted { 2 } else { 0 }
                || restricted
                    && (!losses.iter().any(|e| {
                        e["details"]["declaration"] == pointer
                            && e["reasonCode"] == "openbindings.openapi.schema-not-projected"
                    }) || !losses.iter().any(|e| {
                        e["reasonCode"] == "openbindings.openapi.response-schema-not-projected"
                    }))
            {
                failures.push(format!("{depth} {restricted} {result}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn an_unrecognized_dialect_does_not_supply_directional_annotations() {
    let mut failures = Vec::new();
    for (kind, edition) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let mut components = serde_json_compat::Map::new();
        let mut paths = serde_json_compat::Map::new();
        let mut cases = Vec::new();
        for (label, terminal) in [
            (
                "opaqueRead",
                json!({"$schema":"https://example.test/unrecognized","readOnly":true}),
            ),
            (
                "opaqueWrite",
                json!({"$schema":"https://example.test/unrecognized","writeOnly":true}),
            ),
            (
                "read",
                json!({"$schema":"https://example.test/unrecognized","writeOnly":true}),
            ),
            (
                "write",
                json!({"$schema":"https://example.test/unrecognized","readOnly":true}),
            ),
        ] {
            let mut property = terminal;
            for depth in 0..=40 {
                let name = format!("{label}{depth}");
                if matches!(depth, 1 | 32 | 40) {
                    // The referring schema still has its own, understood dialect.
                    let mut property = property.clone();
                    match label {
                        "read" => property["readOnly"] = json!(true),
                        "write" => property["writeOnly"] = json!(true),
                        _ => {}
                    }
                    let schema = json!({"type":"object","properties":{"id":property,"text":{"type":"string"}},"required":["id","text"]});
                    paths.insert(format!("/{name}"), json!({"post":{"operationId":name,
                        "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                        "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}));
                    cases.push((name, label));
                }
                let key = format!("{label}At{depth}");
                components.insert(key.clone(), property);
                property = json!({"$ref":format!("#/components/schemas/{key}")});
            }
        }
        let source = json!({"openapi":edition,"info":{"title":"Chain","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":paths,
            "components":{"schemas":components}});
        let result = sdk::pull_new(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&source, Some("https://example.test/openapi.json")),
        )
        .await
        .ok()
        .unwrap();
        let offer = Offer::new(&result);
        for (name, label) in cases {
            let op = offer.operation(&name);
            for (side, schema, optional) in [
                (
                    "input",
                    &op["input"]["properties"]["payload"],
                    label == "read",
                ),
                ("output", &op["output"], label == "write"),
            ] {
                let expected = if optional {
                    json!(["text"])
                } else {
                    json!(["id", "text"])
                };
                if schema["required"] != expected {
                    failures.push(format!("{edition} {name} {side} {}", schema["required"]));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn whole_query_media_choice_follows_requirements_at_the_same_instance() {
    let member = json!({"required":["area"]});
    let alias = json!({"$ref":"#/components/schemas/Mandatory"});
    for (rule, unavoidable) in [
        (json!({"allOf":[member]}), true),
        (json!({"allOf":[{},member]}), true),
        (json!({"allOf":[{"allOf":[member]}]}), true),
        (json!({"allOf":[alias]}), true),
        (json!({"allOf":[alias,alias]}), true),
        (json!({"allOf":[{"anyOf":[{},member]}]}), false),
        (json!({"allOf":[{"properties":{"other":member}}]}), false),
        (json!({"allOf":[true,{}]}), false),
    ] {
        for (required, media) in [(true, "text/*"), (false, "text/*"), (true, "text/plain")] {
            let mut schema = rule.clone();
            schema["type"] = json!("object");
            schema["properties"] = json!({"area":{"type":"string"}});
            let api = json!({"openapi":"3.2.1","info":{"title":"Area","version":"1"},
                "servers":[{"url":"https://example.test"}],"components":{"schemas":{"Mandatory":member}},
                "paths":{"/work":{"get":{"operationId":"work","parameters":[{
                    "in":"querystring","name":"filter","required":required,
                    "content":{"application/x-www-form-urlencoded":{"encoding":{"area":{"contentType":media}},"schema":schema}}
                }],"responses":{"204":{"description":"done"}}}}}});
            let result = sdk::result_json(
                &sdk::pulled(&OpenApi::default(), KIND_32, &sdk::source_data(&api, None)).await,
            );
            let offered = result["additions"]["bindings"]["work.api"].is_object();
            assert_eq!(
                offered,
                !(unavoidable && required && media == "text/*"),
                "{rule} {result}"
            );
            assert_eq!(
                result["report"]
                    .to_string()
                    .contains("/querystringPartMedia/area"),
                media == "text/*",
                "{rule} {result}"
            );
        }
    }
}

#[tokio::test]
async fn a_wildcard_without_a_schema_does_not_report_an_omitted_schema_as_fact() {
    let api = json!({"openapi":"3.1.2","info":{"title":"Range","version":"1"},
        "servers":[{"url":"https://example.test"}],"paths":{"/work":{"get":{"operationId":"work",
        "responses":{"200":{"description":"done","content":{"*/*":{}}}}}}}});
    let result = sdk::result_json(
        &sdk::pulled(&OpenApi::default(), KIND_31, &sdk::source_data(&api, None)).await,
    );
    let loss = result["report"]["added"][0]["lossy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["reasonCode"] == "openbindings.openapi.response-schema-not-projected")
        .unwrap();
    let message = loss["message"].as_str().unwrap();
    assert!(
        message.contains("media") && message.contains("if a schema"),
        "{message}"
    );
}

#[tokio::test]
async fn directional_properties_do_not_make_distinct_alternatives_overlap() {
    let mut losses = Vec::new();
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        for flag in ["readOnly", "writeOnly"] {
            let mut property = json!({"type":"integer"});
            property[flag] = json!(true);
            let left = json!({"type":"object","properties":{"id":property}});
            let right =
                json!({"type":"object","required":["id"],"properties":{"id":{"type":"string"}}});
            let mut paths = serde_json_compat::Map::new();
            for (name, schema) in [
                ("choice", json!({"type":"object","oneOf":[left,right]})),
                (
                    "byReference",
                    json!({"type":"object","oneOf":[{"$ref":"#/components/schemas/Left"},right]}),
                ),
                ("negated", json!({"type":"object","not":left})),
            ] {
                paths.insert(format!("/{name}"),json!({"post":{"operationId":name,
                    "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                    "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}));
            }
            let description = json!({"openapi":version,"info":{"title":"Choice","version":"1"},
                "servers":[{"url":"https://example.test"}],"paths":paths,
                "components":{"schemas":{"Left":left}}});
            let offer = sdk::pull_new(
                &OpenApi::default(),
                kind,
                &sdk::source_data(&description, Some("https://example.test/openapi.json")),
            )
            .await
            .ok()
            .unwrap();
            for output in [false, true] {
                for name in ["choice", "byReference", "negated"] {
                    for (value, expected) in [
                        (json!({"id":"blue"}), true),
                        (json!({"id":false}), name == "negated"),
                        (json!({}), name != "negated"),
                    ] {
                        let instance = if output {
                            value
                        } else {
                            json!({"payload":value})
                        };
                        if satisfies(&offer.document, name, output, &instance.to_string())
                            != expected
                        {
                            losses.push(format!("{version} {flag} {name} output={output} {instance} expected {expected}"));
                        }
                    }
                }
            }
        }
    }
    assert!(losses.is_empty(), "{}", losses.join("\n"));
}

fn follow_schema<'a>(offer: &'a Offer, mut schema: &'a Value) -> &'a Value {
    for _ in 0..8 {
        let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
            return schema;
        };
        schema = offer.schema(reference.strip_prefix("#/schemas/").unwrap());
    }
    panic!("unexpected cyclic fixture");
}

#[tokio::test]
async fn modern_matches_keep_the_source_requirements_in_both_directions() {
    let mut issues = Vec::new();
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        for flag in ["readOnly", "writeOnly"] {
            let mut id = json!({"type":"integer","default":7,"examples":[8]});
            id[flag] = json!(true);
            let a = json!({"type":"object","required":["id"],"properties":{"id":id}});
            let left = json!({"$ref":"#/components/schemas/A"});
            let b =
                json!({"type":"object","required":["id"],"properties":{"id":{"type":"string"}}});
            let mut bag = json!({"type":"object","required":["inner"],"properties":{"inner":id}});
            bag[flag] = json!(true);
            let mut paths = serde_json_compat::Map::new();
            for (name, schema) in [
                ("plain", left.clone()),
                ("either", json!({"type":"object","anyOf":[left,b]})),
                ("forward", json!({"type":"object","oneOf":[left,{}]})),
                ("reverse", json!({"type":"object","oneOf":[{},left]})),
                (
                    "switch",
                    json!({"type":"object","if":left,"then":{"required":["t"]},"else":{"required":["e"]}}),
                ),
                ("some", json!({"type":"array","contains":left})),
                (
                    "two",
                    json!({"type":"array","contains":left,"minContains":2}),
                ),
                (
                    "zero",
                    json!({"type":"array","contains":left,"minContains":0,"maxContains":0}),
                ),
                (
                    "split",
                    json!({"type":"object","not":{"allOf":[{"properties":{"id":id}},{"required":["id"]}]}}),
                ),
                (
                    "guard",
                    json!({"type":"object","not":{"required":["bag"],"properties":{"bag":bag}}}),
                ),
            ] {
                paths.insert(format!("/{name}"),json!({"post":{"operationId":name,
                    "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                    "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}));
            }
            let source = json!({"openapi":version,"info":{"title":"Matches","version":"1"},
                "servers":[{"url":"https://example.test"}],"paths":paths,
                "components":{"schemas":{"A":a}}});
            let result = pulled(kind, &source.to_string()).await;
            assert!(result.complete(), "{version} {flag}");
            let offer = Offer::new(&result);
            for output in [false, true] {
                let root = |name| {
                    let op = offer.operation(name);
                    if output {
                        &op["output"]
                    } else {
                        &op["input"]["properties"]["payload"]
                    }
                };
                let relaxed = output == (flag == "writeOnly");
                let plain = follow_schema(&offer, root("plain"));
                assert_eq!(plain["properties"].get("id").is_none(), output && relaxed);
                for schema in [&root("either")["anyOf"][0], &root("some")["contains"]] {
                    let tested = follow_schema(&offer, schema);
                    let field = &tested["properties"]["id"];
                    assert_eq!(field["type"], "integer");
                    assert_eq!(field.get("default").is_none(), output && relaxed);
                    assert_eq!(field.get("examples").is_none(), output && relaxed);
                }
                let mut check = |name: &str, value: Value, expected| {
                    let instance = if output {
                        value
                    } else {
                        json!({"payload":value})
                    };
                    if satisfies(&result.document, name, output, &instance.to_string()) != expected
                    {
                        issues.push(format!(
                            "{version} {flag} {name} output={output} {instance} expected={expected}"
                        ));
                    }
                };
                check("plain", json!({}), relaxed);
                check("either", json!({}), false);
                check("either", json!({"id":7}), true);
                check("either", json!({"id":"7"}), true);
                check("either", json!({"id":false}), false);
                for name in ["forward", "reverse", "split"] {
                    check(name, json!({}), true);
                    check(name, json!({"id":7}), false);
                    check(name, json!({"id":"7"}), true);
                }
                check("switch", json!({"t":1}), false);
                check("switch", json!({"e":1}), true);
                check("switch", json!({"t":1,"e":1}), true);
                check("switch", json!({}), false);
                check("switch", json!({"id":7,"t":1}), true);
                check("switch", json!({"id":7,"e":1}), false);
                for (array, count) in [
                    (json!([]), 0),
                    (json!([{}]), 0),
                    (json!([{"id":"7"}]), 0),
                    (json!([{},{"id":7}]), 1),
                    (json!([{"id":7},{"id":8}]), 2),
                ] {
                    check("some", array.clone(), count >= 1);
                    check("two", array.clone(), count >= 2);
                    check("zero", array, count == 0);
                }
                check("guard", json!({}), true);
                check("guard", json!({"bag":{}}), true);
                check("guard", json!({"bag":{"inner":7}}), false);
                check("guard", json!({"bag":{"inner":false}}), true);
            }
        }
    }
    assert!(issues.is_empty(), "{}", issues.join("\n"));
}

#[tokio::test]
async fn directional_predicates_keep_assertions_without_promoting_samples() {
    let mut issues = Vec::new();
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        for flag in ["readOnly", "writeOnly"] {
            let mut id = json!({"type":"integer","minimum":1,"example":72,"default":71});
            id[flag] = json!(true);
            if kind != KIND_30 {
                id["examples"] = json!([73]);
            }
            let a = json!({"type":"object","required":["id","text"],"additionalProperties":false,
                "properties":{"id":{"$ref":"#/components/schemas/Alias"},
                "text":{"type":"string","example":"ordinary","default":"normal"}}});
            let mut direct = a.clone();
            direct["properties"]["id"] = id.clone();
            let mut b = json!({"type":"object","required":["id","text"],"additionalProperties":false,
                "properties":{"id":{"type":"string"},"text":{"type":"string"}}});
            let mut paths = serde_json_compat::Map::new();
            let left = json!({"$ref":"#/components/schemas/Left"});
            let mut bag = json!({"type":"object","required":["default"],"additionalProperties":false,
                "properties":{"default":{"$ref":"#/components/schemas/Number"}}});
            bag[flag] = json!(true);
            let mut nested = a.clone();
            nested["properties"]["id"] = bag;
            let mut schemas = vec![
                ("ordinary", left.clone()),
                ("choice", json!({"type":"object","oneOf":[left,b]})),
                ("direct", json!({"type":"object","oneOf":[direct,b]})),
                ("negated", json!({"type":"object","not":left})),
                ("nested", json!({"type":"object","not":nested})),
            ];
            b["properties"]["id"] = json!({"type":"integer"});
            schemas.push(("overlap", json!({"type":"object","oneOf":[left,b]})));
            for (name, schema) in schemas {
                paths.insert(format!("/{name}"),json!({"post":{"operationId":name,
                    "requestBody":{"required":true,"content":{"application/json":{"schema":schema}}},
                    "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}));
            }
            let source = json!({"openapi":version,"info":{"title":"Checks","version":"1"},
                "servers":[{"url":"https://example.test"}],"paths":paths,
                "components":{"schemas":{"Left":a,"Id":id,"Alias":{"$ref":"#/components/schemas/Id"},
                "Left-InputCheck":{"type":"boolean"},"Left-OutputCheck":{"type":"boolean"},
                "Id-InputGuard":{"type":"boolean"},"Id-OutputGuard":{"type":"boolean"},
                "Number":{"type":"integer","enum":[71,72],"default":71,"example":72}}}});
            let result = sdk::pull_new(
                &OpenApi::default(),
                kind,
                &sdk::source_data(&source, Some("https://example.test/openapi.json")),
            )
            .await
            .ok()
            .unwrap();
            let offer = Offer::new(&result);
            for output in [false, true] {
                let relaxed = output == (flag == "writeOnly");
                let hidden = relaxed && (output || kind == KIND_30);
                let root = |name| {
                    let op = offer.operation(name);
                    if output {
                        &op["output"]
                    } else {
                        &op["input"]["properties"]["payload"]
                    }
                };
                let ordinary = follow_schema(&offer, root("ordinary"));
                assert_eq!(ordinary["properties"].get("id").is_none(), hidden);
                for name in ["choice", "direct", "negated", "overlap", "nested"] {
                    let branch = if matches!(name, "negated" | "nested") {
                        &root(name)["not"]
                    } else {
                        &root(name)["oneOf"][0]
                    };
                    let a = follow_schema(&offer, branch);
                    let fields = &a["properties"];
                    let field = follow_schema(&offer, &fields["id"]);
                    let number = if name == "nested" {
                        follow_schema(&offer, &field["properties"]["default"])
                    } else {
                        field
                    };
                    let case = format!("{version} {flag} {name} output={output}");
                    if field[flag] != true
                        || number["type"] != "integer"
                        || number.get("default").is_some() == hidden
                        || number.get("examples").is_some() == hidden
                        || fields["text"]["default"] != "normal"
                        || fields["text"]["examples"] != json!(["ordinary"])
                    {
                        issues.push(format!("{case} hidden={hidden} {field} {number}"));
                    }
                    let mut check = |value: Value, expected| {
                        let instance = if output {
                            value
                        } else {
                            json!({"payload":value})
                        };
                        if satisfies(&result.document, name, output, &instance.to_string())
                            != expected
                        {
                            issues.push(format!("{case} {instance} expected={expected}"));
                        }
                    };
                    if name == "nested" {
                        check(json!({"text":"x","id":{"default":71}}), false);
                        check(json!({"text":"x","id":{"default":70}}), true);
                        check(json!({"text":"x","id":{}}), true);
                    } else {
                        let negated = name == "negated";
                        // The 3.0 directional exception still applies. In 3.1
                        // and 3.2 neither alternative matches without id.
                        check(json!({"text":"x"}), (kind == KIND_30 && relaxed) != negated);
                        check(json!({"id":1,"text":"x"}), !negated && name != "overlap");
                        check(json!({"id":0,"text":"x"}), negated || name == "overlap");
                        check(json!({"id":"blue","text":"x"}), name != "overlap");
                        check(json!({"id":false,"text":"x"}), negated);
                        check(json!({"id":1,"text":"x","extra":0}), negated);
                        check(json!({"id":1}), negated);
                    }
                }
            }
            for _ in 0..2 {
                let (report, pulled) = report(result.document.clone()).await;
                assert!(
                    pulled.complete() && report["additions"].as_object().unwrap().is_empty(),
                    "{report}"
                );
                assert!(
                    report["report"]["existing"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|entry| entry["status"] == "current"),
                    "{report}"
                );
            }
        }
    }
    assert!(issues.is_empty(), "{}", issues.join("\n"));
}

#[tokio::test]
async fn a_reference_sibling_only_controls_the_dialects_that_read_it() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let field = json!({"$ref":"#/components/schemas/Leaf","writeOnly":true,"minimum":2,"example":8,"default":9});
        let branch = json!({"type":"object","required":["id"],"properties":{"id":field},"additionalProperties":false});
        let schema = json!({"type":"object","not":branch});
        let source = json!({"openapi":version,"info":{"title":"Siblings","version":"1"},
            "servers":[{"url":"https://example.test"}],
            "paths":{"/test":{"get":{"operationId":"sibling",
            "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}}},
            "components":{"schemas":{"Leaf":{"type":"integer","example":3,"default":4}}}});
        let result = sdk::pull_new(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&source, Some("https://example.test/openapi.json")),
        )
        .await
        .ok()
        .unwrap();
        let offer = Offer::new(&result);
        let field = &offer.operation("sibling")["output"]["not"]["properties"]["id"];
        let leaf = follow_schema(&offer, field);
        assert_eq!(leaf["type"], "integer");
        assert!(field.get("examples").is_none() && field.get("default").is_none());
        assert_eq!(leaf.get("default").is_some(), kind == KIND_30);
        assert_eq!(leaf.get("examples").is_some(), kind == KIND_30);
        for (value, want) in [
            // The negated schema requires id, even beside a modern writeOnly.
            ("{}", true),
            (r#"{"id":1}"#, kind != KIND_30),
            (r#"{"id":2}"#, false),
            (r#"{"id":false}"#, true),
        ] {
            assert_eq!(
                satisfies(&result.document, "sibling", true, value),
                want,
                "{kind} {value}"
            );
        }
    }
}

#[tokio::test]
async fn embedded_resources_keep_their_own_dialect_during_projection() {
    for (kind, edition) in [(KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let mut paths = serde_json_compat::Map::new();
        for (name, dialect) in [
            ("opaque", "https://example.test/unrecognized"),
            ("known", "https://json-schema.org/draft/2020-12/schema"),
        ] {
            let schema = |side: &str| {
                json!({
                    "type":"object","required":["id"],"properties":{"id":{
                        "$id":format!("https://example.test/{name}/{side}"),
                        "$schema":dialect,"type":"integer","default":72
                    }}
                })
            };
            paths.insert(format!("/{name}"), json!({"post":{"operationId":name,
                "requestBody":{"required":true,"content":{"application/json":{"schema":schema("input")}}},
                "responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema("output")}}}}}}));
        }
        let source = json!({"openapi":edition,"info":{"title":"Dialects","version":"1"},
            "servers":[{"url":"https://example.test"}],"paths":paths});
        let result = sdk::pull_new(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&source, Some("https://example.test/openapi.json")),
        )
        .await
        .ok()
        .unwrap();
        let offer = Offer::new(&result);
        for name in ["known", "opaque"] {
            let op = offer.operation(name);
            for schema in [&op["input"]["properties"]["payload"], &op["output"]] {
                assert_eq!(schema["required"], json!(["id"]), "{edition} {name}");
                let id = &schema["properties"]["id"];
                if name == "known" {
                    assert_eq!(id["type"], "integer");
                    assert_eq!(id["default"], 72);
                } else {
                    assert_eq!(id, &json!({}), "{edition} {schema}");
                }
            }
        }
        assert!(!offer.losses("opaque").is_empty());
    }
}

fn text_search(version: &str, location: &str, schema: Value, required: bool) -> Value {
    json!({
        "openapi":version,"info":{"title":"Numbers","version":"1"},
        "servers":[{"url":"https://numbers.example.test"}],
        "paths":{"/find":{"get":{"operationId":"find","parameters":[{
            "in":location,"name":"q","required":required,
            "content":{"text/plain":{"schema":schema}}
        }],"responses":{"204":{"description":"empty"}}}}}
    })
}

#[tokio::test]
async fn a_text_query_keeps_the_operations_numeric_and_boolean_choices() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let number = json!({"type":"number"});
        let integer = json!({"type":"integer"});
        let boolean = json!({"type":"boolean"});
        let choice = json!({"oneOf":[integer,boolean]});
        for (schema, value, outside) in [
            (json!({"type":"integer","enum":[7]}), "7", "8"),
            (json!({"allOf":[number,integer]}), "7", "2.5"),
            (json!({"allOf":[integer,number]}), "7", "2.5"),
            (json!({"type":"number","enum":[2.5]}), "2.5", "7"),
            (boolean, "false", "0"),
            (choice.clone(), "true", "2.5"),
            (choice, "7", "2.5"),
        ] {
            let api = text_search(version, "query", schema.clone(), true);
            let result = pulled(kind, &api.to_string()).await;
            let offer = Offer::new(&result);
            let member = &offer.operation("find")["input"]["properties"]["q"];
            assert_eq!(member, &schema, "{version} text query {value}");
            assert!(offer.losses("find").is_empty());
            assert_eq!(offer.data("find")["input"], json!({"query":{"q":"q"}}));
            let doc = &result.document;
            let input = format!(r#"{{"q":{value}}}"#);
            let wrong = format!(r#"{{"q":{outside}}}"#);
            assert!(satisfies(doc, "find", false, &input));
            assert!(!satisfies(doc, "find", false, &wrong));
            assert!(!satisfies(doc, "find", false, "{}"));
            let (wire, _) = run(doc, "find", &input, None, reply(204, None, "")).await;
            let target = format!("https://numbers.example.test/find?q={value}");
            assert_eq!(wire.target, target);
        }
    }
}

#[tokio::test]
async fn text_still_refuses_containers_and_keeps_mixed_choices() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2"), (KIND_32, "3.2.1")] {
        let object = json!({"type":"object"});
        let array = json!({"type":"array","items":{"type":"string"}});
        for (schema, input, scalar) in [
            (object.clone(), r#"{"q":{}}"#, false),
            (array.clone(), r#"{"q":[]}"#, false),
            (json!({"oneOf":[array,object]}), r#"{"q":[]}"#, false),
            (
                json!({"oneOf":[object,{"type":"boolean"}]}),
                r#"{"q":{}}"#,
                true,
            ),
        ] {
            let api = text_search(version, "query", schema.clone(), false);
            let result = pulled(kind, &api.to_string()).await;
            let offer = Offer::new(&result);
            let member = &offer.operation("find")["input"]["properties"]["q"];
            if scalar {
                assert_eq!(member, &schema, "{version} mixed text query");
                assert!(offer.losses("find").is_empty());
                assert!(satisfies(&result.document, "find", false, "{}"));
                let given = r#"{"q":false}"#;
                let doc = &result.document;
                let (wire, _) = run(doc, "find", given, None, reply(204, None, "")).await;
                assert_eq!(wire.target, "https://numbers.example.test/find?q=false");
            } else {
                assert_eq!(member, &json!({}));
                let expected = "openbindings.openapi.schema-not-projected";
                assert_eq!(offer.losses("find"), [expected]);
            }
            let seen = Seen::default();
            let provider =
                OpenApi::default().with_transport(host(seen.clone(), reply(204, None, "")));
            let request = BindingRequest::new(result.document, "find.api");
            let (out, why) = sdk::diagnosed(&provider, request, &[input]).await;
            assert_eq!(out.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let reason = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(reason.code(), "parameter-value-unsendable");
            assert!(seen.borrow().is_empty());
        }
    }
}

#[tokio::test]
async fn whole_query_text_and_swagger_inline_types_keep_their_own_shapes() {
    use openbindings_openapi::KIND_20;
    let fixed = json!({"type":"boolean","const":true});
    let api = text_search("3.2.1", "querystring", fixed.clone(), true);
    let result = pulled(KIND_32, &api.to_string()).await;
    let offer = Offer::new(&result);
    let member = &offer.operation("find")["input"]["properties"]["q"];
    assert_eq!(member, &fixed, "whole text query");
    assert!(offer.losses("find").is_empty());
    let doc = &result.document;
    assert!(!satisfies(doc, "find", false, r#"{"q":false}"#));
    let input = r#"{"q":true}"#;
    let (wire, _) = run(doc, "find", input, None, reply(204, None, "")).await;
    assert_eq!(wire.target, "https://numbers.example.test/find?true");

    let legacy = json!({
        "swagger":"2.0","info":{"title":"Numbers","version":"1"},
        "host":"numbers.example.test","schemes":["https"],
        "paths":{"/find":{"get":{"operationId":"find","parameters":[{
            "in":"query","name":"q","required":true,"type":"integer","enum":[7,8]
        }],"responses":{"204":{"description":"empty"}}}}}
    });
    let doc = adopted(KIND_20, &legacy.to_string()).await;
    assert!(!satisfies(&doc, "find", false, r#"{"q":9}"#));
    let input = r#"{"q":7}"#;
    assert!(satisfies(&doc, "find", false, input));
    let (wire, _) = run(&doc, "find", input, None, reply(204, None, "")).await;
    assert_eq!(wire.target, "https://numbers.example.test/find?q=7");
}
