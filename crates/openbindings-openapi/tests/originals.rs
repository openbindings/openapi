//! Calls through bindings pulled from publishers' own OpenAPI 3.0 and 3.1 descriptions.
//!
//! Each case pulls the original as published, invokes one pulled binding through a recording
//! transport, and compares the whole request with one written by hand from the description
//! and the kind's rules (OpenAPI 3.1 kind §9; OpenAPI 3.0 kind for its differences). No
//! service is contacted.
//!
//! `fixtures/originals/` carries one original and, in its README, says where to get the other
//! five and why they are not here. Those tests are ignored unless asked for:
//!
//! ```sh
//! ORIGINALS=/path/to/originals cargo test --locked --test originals -- --include-ignored
//! ```
//!
//! With `ORIGINAL_CALLS` naming a file, each verified call is added to it as one JSON line.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_30, KIND_31, OpenApi, Options};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, io::Write as _, path::PathBuf, pin::Pin, rc::Rc, sync::Arc};

/// One call of a pulled binding, and the request the description asks for.
struct Call {
    path: &'static str,
    method: &'static str,
    input: Value,
    context: Option<Value>,
    target: &'static str,
    /// Every field but `Accept-Encoding`, which belongs to the host, in name order.
    headers: &'static [(&'static str, &'static str)],
    body: Option<Value>,
    status: u16,
    /// The success media type as the description writes it. A pulled binding requires its
    /// parameters of the response (OA31-117).
    media: &'static str,
    reply: Value,
}

#[derive(Debug)]
struct Wire {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}
type Seen = Rc<RefCell<Vec<Wire>>>;

/// A host that records each request and answers it with `status` and `text` as `media`.
fn recorder(
    seen: Seen,
    status: u16,
    media: &'static str,
    text: String,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let (seen, text) = (seen.clone(), text.clone());
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        let field = |h: &Header| {
                            let value = String::from_utf8(h.value().to_vec()).unwrap();
                            (h.name().to_ascii_lowercase(), value)
                        };
                        seen.borrow_mut().push(Wire {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
                            headers: wire.headers().iter().map(field).collect(),
                            body: wire.body().map(|b| b.to_vec()),
                        });
                        let mut response = ResponseInput::new(
                            status,
                            vec![Header::new("content-type", media)],
                            Arc::from(text.as_bytes()),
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

/// An original this repository does not carry, from the directory `ORIGINALS` names. The
/// expected requests were worked out from a file of exactly `bytes` bytes.
fn supplied(name: &str, bytes: usize) -> String {
    let folder = std::env::var_os("ORIGINALS")
        .expect("ORIGINALS names a directory prepared as fixtures/originals/README.md says");
    let path = PathBuf::from(folder).join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    assert_eq!(
        text.len(),
        bytes,
        "{path:?} is another revision; check it against fixtures/originals/SHA256SUMS"
    );
    text
}

/// The adapter with the document budgets ob gives it: GitHub's descriptions pass the
/// library's default of 8 MiB.
fn adapter() -> OpenApi {
    let mut options = Options::default();
    options.limits.document_bytes = 72 << 20;
    options.limits.nodes = 3_000_000;
    options.graph_limits.original_bytes = 72 << 20;
    options.graph_limits.nodes = 3_000_000;
    options.graph_limits.retained_bytes = 288 << 20;
    options.source_bytes = 72 << 20;
    options.result_bytes = 72 << 20;
    OpenApi::new(options).unwrap()
}

/// Pull `text`, then make each call through the binding the pull offers for its target.
async fn verify(name: &str, kind: &str, text: &str, location: Option<&str>, calls: &[Call]) {
    let mut data = json!({"document": text});
    if let Some(location) = location {
        data["location"] = json!(location);
    }
    let pulled = sdk::pull_new(&adapter(), kind, &data.to_string())
        .await
        .unwrap_or_else(|error| panic!("{name}: {}", sdk::operational(error)));
    for call in calls {
        let at = format!("{name} {} {}", call.method, call.path);
        let binding = sdk::binding_for(&pulled.result, call.path, call.method)
            .unwrap_or_else(|| panic!("{at}: the pull offers it"));
        let mut request = BindingRequest::new(pulled.document.clone(), binding.clone());
        if let Some(context) = &call.context {
            request = request.with_context(sdk::context(context));
        }
        let seen = Seen::default();
        let provider = adapter().with_transport(recorder(
            seen.clone(),
            call.status,
            call.media,
            call.reply.to_string(),
        ));
        let input = call.input.to_string();
        let (result, why) = sdk::diagnosed(&provider, request, &[&input]).await;
        let values = result.unwrap_or_else(|e| {
            let why = why.map(|why| why.to_string()).unwrap_or_default();
            panic!("{at}: {} {why}", e.code())
        });

        let seen = seen.borrow();
        assert_eq!(seen.len(), 1, "{at}: one request");
        let wire = &seen[0];
        assert_eq!(wire.method, call.method.to_ascii_uppercase(), "{at}");
        assert_eq!(wire.target, call.target, "{at}");
        let mut headers = wire.headers.clone();
        // The one coding a host that removes none may name (OA31-106).
        headers.retain(|(n, v)| n != "accept-encoding" || v != "identity");
        headers.sort();
        let expected: Vec<(String, String)> = call
            .headers
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect();
        assert_eq!(headers, expected, "{at}");
        let body: Option<Value> = wire
            .body
            .as_deref()
            .map(|b| serde_json_compat::from_slice(b).unwrap());
        assert_eq!(body, call.body, "{at}");
        // The reply is a JSON body under a declared success status, so it is the output.
        let values: Vec<Value> = values
            .iter()
            .map(|v| serde_json_compat::from_str(v).unwrap())
            .collect();
        assert_eq!(values, std::slice::from_ref(&call.reply), "{at}");
        record(name, kind, call, &binding);
    }
}

fn record(name: &str, kind: &str, call: &Call, binding: &str) {
    let Some(path) = std::env::var_os("ORIGINAL_CALLS") else {
        return;
    };
    let row = json!({
        "original": name, "kind": kind, "binding": binding,
        "method": call.method, "path": call.path, "target": call.target,
        "body": call.body.is_some(), "transport": "mock", "outcome": "verified",
    });
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{row}").unwrap();
}

/// Security is one query API key, declared for the whole API. The key follows every
/// parameter (OA31-069), and `where` is encoded outside the unreserved set (OA31-064).
#[tokio::test]
#[ignore = "requires explore-3.0.json in ORIGINALS"]
async fn explore_30() {
    let call = Call {
        path: "/catalog/datasets/{dataset_id}/records",
        method: "get",
        input: json!({
            "refine": "country:France", "limit": 5, "dataset_id": "world cities",
            "where": "population > 1000 and name like \"Orl\u{e9}ans\""
        }),
        context: Some(json!({"credentials": {
            "https://data.opendatasoft.com": {"apikey": "synthetic key"}
        }})),
        target: "https://data.opendatasoft.com/api/explore/v2.1/catalog/datasets/world%20cities/records\
                 ?where=population%20%3E%201000%20and%20name%20like%20%22Orl%C3%A9ans%22\
                 &limit=5&refine=country%3AFrance&apikey=synthetic%20key",
        headers: &[("accept", "application/json; charset=utf-8")],
        body: None,
        status: 200,
        media: "application/json; charset=utf-8",
        reply: json!({"total_count": 1, "results": [{"name": "Orl\u{e9}ans"}]}),
    };
    let text = supplied("explore-3.0.json", 45_953);
    verify("explore-3.0", KIND_30, &text, None, &[call]).await;
}

/// The description declares no security and only GET. The first call has a path parameter
/// and date-times; the second repeats an array's name for each item, the `form` default.
#[tokio::test]
#[ignore = "requires digitraffic-3.0.json in ORIGINALS"]
async fn digitraffic_30() {
    let calls = [
        Call {
            path: "/api/weather/v2/stations/{id}/data/history",
            method: "get",
            input: json!({"id": 1012, "sensorId": 7,
                "to": "2026-01-01T02:00:00+02:00", "from": "2026-01-01T00:00:00Z"}),
            context: None,
            target: "https://tie.digitraffic.fi/api/weather/v2/stations/1012/data/history\
                     ?from=2026-01-01T00%3A00%3A00Z&to=2026-01-01T02%3A00%3A00%2B02%3A00&sensorId=7",
            headers: &[("accept", "application/json; charset=utf-8")],
            body: None,
            status: 200,
            media: "application/json;charset=UTF-8",
            reply: json!({"id": 1012, "values": []}),
        },
        Call {
            path: "/api/maintenance/v1/tracking/routes",
            method: "get",
            input: json!({"taskId": ["SALTING", "BRUSHING"], "xMin": 20.5, "yMax": 61,
                "domain": ["state-roads"]}),
            context: None,
            target: "https://tie.digitraffic.fi/api/maintenance/v1/tracking/routes\
                     ?xMin=20.5&yMax=61&taskId=SALTING&taskId=BRUSHING&domain=state-roads",
            headers: &[("accept", "application/json; charset=utf-8")],
            body: None,
            status: 200,
            media: "application/json;charset=UTF-8",
            reply: json!({"type": "FeatureCollection", "features": []}),
        },
    ];
    let text = supplied("digitraffic-3.0.json", 239_140);
    verify("digitraffic-3.0", KIND_30, &text, None, &calls).await;
}

/// The same two operations in GitHub's 3.0 and 3.1 descriptions. Neither declares security.
fn github_calls() -> [Call; 2] {
    let issue = json!({"title": "Found a bug", "labels": ["bug", {"name": "ui"}],
        "milestone": 1, "assignees": []});
    [
        Call {
            path: "/repos/{owner}/{repo}/issues",
            method: "get",
            input: json!({"owner": "octo-org", "repo": "hello.world", "per_page": 50,
                "since": "2026-01-02T03:04:05Z", "labels": "bug,@high", "state": "all"}),
            context: None,
            target: "https://api.github.com/repos/octo-org/hello.world/issues\
                     ?state=all&labels=bug%2C%40high&since=2026-01-02T03%3A04%3A05Z&per_page=50",
            headers: &[("accept", "application/json")],
            body: None,
            status: 200,
            media: "application/json",
            reply: json!([]),
        },
        Call {
            path: "/repos/{owner}/{repo}/issues",
            method: "post",
            input: json!({"owner": "octo-org", "repo": "hello.world", "payload": issue}),
            context: None,
            target: "https://api.github.com/repos/octo-org/hello.world/issues",
            headers: &[
                ("accept", "application/json"),
                ("content-type", "application/json"),
            ],
            body: Some(issue),
            status: 201,
            media: "application/json",
            reply: json!({"number": 1347}),
        },
    ]
}

#[tokio::test]
#[ignore = "requires github-3.0.json in ORIGINALS"]
async fn github_30() {
    let text = supplied("github-3.0.json", 14_583_513);
    verify("github-3.0", KIND_30, &text, None, &github_calls()).await;
}

#[tokio::test]
#[ignore = "requires github-3.1.json in ORIGINALS"]
async fn github_31() {
    let text = supplied("github-3.1.json", 14_704_132);
    verify("github-3.1", KIND_31, &text, None, &github_calls()).await;
}

/// The description declares only GET. `quotes` is a string that holds a list, so its comma
/// is data and is encoded.
#[tokio::test]
#[ignore = "requires frankfurter-3.1.json in ORIGINALS"]
async fn frankfurter_31() {
    let call = Call {
        path: "/rates",
        method: "get",
        input: json!({"quotes": "EUR,GBP", "base": "USD", "group": "month",
            "from": "2024-01-01", "to": "2024-03-31"}),
        context: None,
        target: "https://api.frankfurter.dev/v2/rates\
                 ?from=2024-01-01&to=2024-03-31&base=USD&quotes=EUR%2CGBP&group=month",
        headers: &[("accept", "application/json")],
        body: None,
        status: 200,
        media: "application/json",
        reply: json!([{"date": "2024-01-01", "base": "USD", "quote": "EUR", "rate": 0.92}]),
    };
    let text = supplied("frankfurter-3.1.json", 32_339);
    verify("frankfurter-3.1", KIND_31, &text, None, &[call]).await;
}

/// The server is relative, so the retrieval location decides the origin. The GET accepts
/// OAuth or a header key, and its context elects the key; the POST accepts OAuth alone. The body is
/// declared as JSON and XML, of which JSON is the one JSON type (OA31-033).
#[tokio::test]
async fn petstore_31() {
    const TEXT: &str = include_str!("fixtures/originals/petstore-3.1.json");
    let credential = |scheme: &str| {
        Some(json!({"credentials": {
            "https://petstore31.swagger.io": {scheme: "synthetic-credential"}
        }}))
    };
    let pet = json!({"id": 7, "name": "Rex", "photoUrls": ["https://img.example/7"],
        "category": {"id": 1, "name": "dogs"}, "status": "available"});
    let calls = [
        Call {
            path: "/pet/{petId}",
            method: "get",
            input: json!({"petId": 7}),
            context: credential("api_key").map(|mut context| {
                context["security"] = json!(["api_key"]);
                context
            }),
            target: "https://petstore31.swagger.io/api/v31/pet/7",
            headers: &[
                ("accept", "application/json"),
                ("api_key", "synthetic-credential"),
            ],
            body: None,
            status: 200,
            media: "application/json",
            reply: pet.clone(),
        },
        Call {
            path: "/pet",
            method: "post",
            input: json!({"payload": pet}),
            context: credential("petstore_auth"),
            target: "https://petstore31.swagger.io/api/v31/pet",
            headers: &[
                ("accept", "application/json"),
                ("authorization", "Bearer synthetic-credential"),
                ("content-type", "application/json"),
            ],
            body: Some(pet.clone()),
            status: 200,
            media: "application/json",
            reply: pet.clone(),
        },
    ];
    let location = "https://petstore31.swagger.io/api/v31/openapi.json";
    verify("petstore-3.1", KIND_31, TEXT, Some(location), &calls).await;
}
