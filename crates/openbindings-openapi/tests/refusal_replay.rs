//! Replays the refusal audit fixtures through the public carrier for each cause.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings_invocation::{BindingRequest, CancellationToken, InvocationError};
use openbindings_kind_description::{
    CheckFailure, CheckResult, CheckSourceRequest, DescribeKindRequest, KindDescriptorExt,
    KindError, SourceCheckerExt,
};
use openbindings_openapi::{
    Cancellation, Diagnostic, DirectLoopback, Header, OpenApi, Options, Outcome, Preflight,
    ResourceInput, Transport, TransportReport, diagnostics::Code, transport::*,
};
use openbindings_source_pull::{PullError, PullFailure, PullRequest, SourcePullerExt};
use sdk::{Call, TestCall};
use serde_json_compat::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    future::Future,
    pin::Pin,
    rc::Rc,
};
fn code(s: &str) -> Code {
    match s {
        "TransportFailure" => Code::TransportFailure,
        "NotSent" => Code::NotSent,
        "InvalidDestination" => Code::InvalidDestination,
        "Limit" => Code::Limit,
        "HostCapability" => Code::HostCapability,
        "OpaqueRedirect" => Code::OpaqueRedirect,
        "InvalidHostEvidence" => Code::InvalidHostEvidence,
        "EmptyBody" => Code::EmptyBody,
        "CredentialOrigin" => Code::CredentialOrigin,
        "Cancelled" => Code::Cancelled,
        "IncompleteBody" => Code::IncompleteBody,
        "IncompleteHeaders" => Code::IncompleteHeaders,
        _ => panic!("unknown fixture diagnostic code {s}"),
    }
}
fn options(x: &Value) -> Options {
    let mut o = Options::default();
    let q = &x["options"];
    macro_rules! nums{($obj:expr,$val:expr, $($k:ident),+)=>{$(if let Some(n)=$val[stringify!($k)].as_u64(){$obj.$k=n as usize;})+}}
    nums!(o, q, source_bytes, result_bytes, context_bytes);
    nums!(
        o.limits,
        q["limits"],
        document_bytes,
        depth,
        nodes,
        operations,
        reference_steps,
        descriptor_work,
        schema_fact_work,
        schema_fact_depth,
        body_bytes,
        form_parts,
        form_metadata_bytes,
        form_work,
        boundary_attempts,
        target_bytes,
        headers,
        number_conversion_chars,
        cached_operations,
        redirects
    );
    nums!(
        o.graph_limits,
        q["graph_limits"],
        resources,
        original_bytes,
        retained_bytes,
        nodes,
        reference_edges,
        identities,
        layout_roots,
        metadata_bytes
    );
    if let Some(b) = q["caller_base_url"].as_bool() {
        o.caller_base_url = b;
    }
    if let Some(d) = q["direct_loopback"].as_str() {
        if d == "Every" {
            o.direct_loopback = DirectLoopback::Every
        } else if d.starts_with("Origins(") {
            o.direct_loopback = DirectLoopback::Origins(
                d.split('"').skip(1).step_by(2).map(str::to_owned).collect(),
            );
        }
    }
    if let Some(ds) = q["location_documents"].as_object() {
        for (k, v) in ds {
            o.location_documents
                .insert(k.clone(), v.as_str().unwrap().as_bytes().into());
        }
    }
    if let Some(resources) = x["resources"].as_array() {
        for resource in resources {
            let mut res = ResourceInput::at(
                resource["uri"].as_str().unwrap(),
                resource["document"].to_string().into_bytes(),
            )
            .unwrap();
            if let Some(ptr) = resource["path_item"].as_str() {
                use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
                let ed = if resource["kind"] == openbindings_openapi::KIND_30 {
                    Edition::OpenApi30
                } else {
                    Edition::OpenApi31
                };
                res = res.layout(openbindings_openapi::ResourceLayout::new().protocol(
                    ptr,
                    ReferenceKind::PathItem,
                    ed,
                ));
            }
            o.resources.push(res);
        }
    }
    if x["bad_resource"] == true {
        o.resources.push(ResourceInput::anonymous(&b"{"[..]));
    }
    if x["resource_collision"] == true {
        o.resources
            .push(ResourceInput::at("https://example.invalid/doc", &b"{}"[..]).unwrap())
    }
    if x["duplicate_identity"] == true {
        for b in [br#"{"a":1}"#.as_slice(), br#"{"b":2}"#.as_slice()] {
            o.resources
                .push(ResourceInput::at("urn:audit:part", b).unwrap());
        }
    }
    o
}
fn byte_vec(v: &Value) -> Vec<u8> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .map(|n| n as u8)
        .collect()
}

fn normal_code(code: &str) -> &str {
    code.strip_prefix("openbindings.openapi.").unwrap_or(code)
}

fn admission(error: &openbindings_openapi::Error) -> Value {
    json!({
        "code": error.code(),
        "kind": format!("{:?}", error.kind()),
        "limit": error.limit(),
        "message": error.to_string(),
        "remedy": error.remedy().map(|r| json!({"kind":r.kind(),"target":r.target()})),
    })
}

fn collect(value: &Value, parent: Option<&Value>, found: &mut Vec<Value>) {
    if let Some(fields) = value.as_object() {
        if fields.contains_key("message") {
            let mut entry = value.clone();
            for key in ["binding", "operation"] {
                if entry.get(key).is_none()
                    && let Some(identity) = parent.and_then(|p| p.get(key))
                {
                    entry[key] = identity.clone();
                }
            }
            found.push(entry);
        }
        for field in fields.values() {
            collect(field, Some(value), found);
        }
    } else if let Some(entries) = value.as_array() {
        for entry in entries {
            collect(entry, parent, found);
        }
    }
}
fn report_entry(report: Value, locator: &Value) -> Value {
    let mut found = Vec::new();
    collect(&report["report"], None, &mut found);
    let code = |v: &Value| {
        v["reasonCode"]
            .as_str()
            .or_else(|| v["code"].as_str())
            .map(normal_code)
            .unwrap_or_default()
            .to_owned()
    };
    let want = code(locator);
    let score = |entry: &Value| {
        let got = code(entry);
        let identity = ["item", "binding", "operation", "schema"]
            .iter()
            .filter(|key| locator.get(**key).is_some())
            .all(|key| locator[*key] == entry[*key]);
        if want != got || !identity {
            return 0;
        }
        let mut score = 1;
        for key in [
            "target",
            "inputPointer",
            "name",
            "path",
            "declaration",
            "resources",
        ] {
            if locator["details"].get(key).is_some()
                && locator["details"][key] == entry["details"][key]
            {
                score += 8;
            }
        }
        score + u32::from(locator["status"] == entry["status"])
    };
    found
        .into_iter()
        .filter(|e| score(e) > 0)
        .max_by_key(score)
        .map_or(Value::Null, |mut entry| {
            if matches!(
                entry["status"].as_str(),
                Some("excluded" | "invalid" | "implementation-unsupported")
            ) {
                entry["exhaustive"] = report["report"]["exhaustive"].clone();
            }
            entry
        })
}
async fn exchange(
    request: PreparedRequest,
    cancellation: Cancellation,
    reply: Value,
    sent: Rc<RefCell<Vec<Value>>>,
) -> Outcome {
    if reply["dispatch"] == "NotDispatched" {
        let cause = if reply["config"] == true {
            Diagnostic::from(openbindings_openapi::diagnostics::HostRefusal::Configuration)
        } else {
            Diagnostic::new(code(reply["clientCode"].as_str().unwrap()))
        };
        return Outcome::not_dispatched(cause, false, reply["hostDetail"].as_str().map(Into::into));
    }
    request
        .invoke(
            cancellation,
            &HostCapabilities::programmable(),
            move |wire, _| async move {
                sent.borrow_mut().push(json!({
                    "method":wire.method().as_str(), "target":wire.target(),
                    "headers":wire.headers().iter().map(|h| (h.name(), String::from_utf8_lossy(h.value()))).collect::<Vec<_>>(),
                    "body":wire.body().map(|b| String::from_utf8_lossy(b).into_owned())
                }));
                let response = reply["status"].as_u64().map(|status| {
                    let headers = reply["headers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|field| Header::new(field[0].as_str().unwrap(), byte_vec(&field[1])))
                        .collect();
                    let state = match reply["bodyState"].as_str() {
                        Some("Some(Failed)") => BodyState::Failed,
                        Some("Some(Truncated)") => BodyState::Truncated,
                        _ => BodyState::Complete,
                    };
                    let provenance = match reply["provenance"].as_str() {
                        Some("Some(Decoded)") => Provenance::Decoded,
                        Some("Some(Unknown)") => Provenance::Unknown,
                        Some("Some(HostDelivered)") => Provenance::HostDelivered,
                        _ => Provenance::Wire,
                    };
                    let body = reply["zero_octets"].as_u64().map_or_else(
                        || byte_vec(&reply["bytes"]),
                        |count| vec![0; count as usize],
                    );
                    let mut received =
                        ResponseInput::new(status as u16, headers, body.into(), state, provenance);
                    received.opaque_redirect = reply["clientCode"] == "OpaqueRedirect";
                    if reply["headerDelivery"] == "Some(Complete)" {
                        received.header_delivery = HeaderDelivery::Complete;
                    }
                    received
                });
                let upload = match reply["upload"].as_str() {
                    Some("Complete") => UploadState::Complete,
                    Some("Incomplete") => UploadState::Incomplete,
                    Some("NotStarted") => UploadState::NotStarted,
                    _ => UploadState::Unknown,
                };
                TransportResult {
                    upload,
                    response,
                    error_detail: reply["hostDetail"].as_str().map(Into::into),
                }
            },
        )
        .await
}

struct FixtureTransport {
    sent: Rc<RefCell<Vec<Value>>>,
    replies: RefCell<VecDeque<Value>>,
    calls: Rc<Cell<usize>>,
}

impl Transport for FixtureTransport {
    type Execution<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;

    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Self::Execution<'_> {
        self.execute_with_report(request, cancellation, TransportReport::default())
    }

    fn execute_with_report(
        &self,
        request: PreparedRequest,
        cancellation: Cancellation,
        report: TransportReport,
    ) -> Self::Execution<'_> {
        self.calls.set(self.calls.get() + 1);
        let reply = self.replies.borrow_mut().pop_front().unwrap_or_else(
            || json!({"status": 204, "upload": "Complete", "headerDelivery": "Some(Complete)"}),
        );
        if reply["invalidContentCoding"] == true {
            report.invalid_content_coding();
        }
        Box::pin(exchange(request, cancellation, reply, self.sent.clone()))
    }
}

async fn observe(x: &Value, locator: &Value) -> Value {
    let o = options(x);
    let mode = x["mode"].as_str().unwrap();
    if mode == "yaml" {
        let mut limits = o.limits;
        if x["bound"] == "nodes" {
            limits.nodes = x["maximum"].as_u64().unwrap_or(1) as usize
        } else if x["bound"] == "document_bytes" {
            limits.document_bytes = x["maximum"].as_u64().unwrap_or(1) as usize
        }
        return openbindings_openapi::check_description_yaml(
            x["bytes"].as_str().unwrap().as_bytes(),
            &limits,
        )
        .err()
        .map_or(Value::Null, |e| admission(&e));
    }
    let o = match OpenApi::new(o) {
        Ok(p) => p,
        Err(e) => return admission(&e),
    };
    if mode == "describe" {
        return match o
            .describe_kind(
                DescribeKindRequest::new(x["kind"].as_str().unwrap()).unwrap(),
                CancellationToken::new(),
            )
            .await
        {
            Err(KindError::Provider(e)) => admission(&e),
            _ => Value::Null,
        };
    }
    if mode == "check" {
        let request = CheckSourceRequest::new(
            x["kind"].as_str().unwrap(),
            x["data_raw"]
                .as_str()
                .map(|s| openbindings::JsonValue::parse(s).unwrap()),
            None,
        )
        .unwrap();
        return match o.check_source(request, CancellationToken::new()).await {
            Ok(CheckResult::Rejected(r)) => {
                let result: Value = serde_json_compat::from_str(&r.value().value().text()).unwrap();
                let r = &result["rejection"];
                json!({"code":normal_code(r["code"].as_str().unwrap()),"message":r["message"],
                       "class":r["data"]["class"],"remedy":r["data"]["remedy"]})
            }
            Err(KindError::Provider(CheckFailure::Operational(e))) => admission(&e),
            _ => Value::Null,
        };
    }
    let Some(raw) = x["obi_raw"].as_str() else {
        return Value::Null;
    };
    let Some(doc) = openbindings::Document::parse(raw)
        .ok()
        .and_then(|d| d.validate().ok()?.conformant())
    else {
        return Value::Null;
    };
    if matches!(mode, "pull" | "pull_error") {
        let mut request = PullRequest::new(doc, x["source"].as_str().unwrap_or("api"));
        if let Some(prefix) = x["keyPrefix"].as_str() {
            request = request.with_key_prefix(prefix).unwrap()
        }
        return match o.pull_source(request, CancellationToken::new()).await {
            Ok(answer) => answer.into_pulled().map_or(Value::Null, |(r, _)| {
                let report = serde_json_compat::from_str(&r.value().value().text()).unwrap();
                if x["offer"] == true {
                    json!({"offer":report})
                } else {
                    report_entry(report, locator)
                }
            }),
            Err(PullError::Provider(PullFailure::Operational(e))) => admission(&e),
            _ => Value::Null,
        };
    }
    let mut req = if let Some(raw) = x["opening_raw"].as_str() {
        BindingRequest::from_json(&openbindings::JsonValue::parse(raw).unwrap()).unwrap()
    } else {
        BindingRequest::new(doc, x["binding"].as_str().unwrap())
    };
    if !x["context"].is_null() {
        req = req.with_context(sdk::context(&x["context"]))
    }
    let replies = RefCell::new(
        x["host"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect::<VecDeque<_>>(),
    );
    let transport_calls = Rc::new(Cell::new(0));
    let sent = Rc::new(RefCell::new(Vec::new()));
    let provider = o.with_transport(FixtureTransport {
        sent: sent.clone(),
        replies,
        calls: Rc::clone(&transport_calls),
    });

    if mode == "preflight" {
        return match provider.preflight_details(&req, &CancellationToken::new()) {
            Ok(Preflight::Refused(r)) => {
                json!({"code":r.code(),"message":r.message(),"class":r.class().map(|c|c.as_str()),
                "remedy":{"kind":r.remedy().kind(),"target":r.remedy().target()}})
            }
            Ok(Preflight::Ready) => json!({"preflight":"ready"}),
            Ok(Preflight::Challenge(c)) => {
                json!({"preflight":"challenge","schema":c.schema().value().text()})
            }
            other => panic!("unexpected preflight: {other:?}"),
        };
    }
    let input = x["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let (terminal, diagnostic) = sdk::diagnosed(&provider, req, &input).await;
    let used_hops = transport_calls.get();
    if x["wire"] == true {
        return json!({"requests": *sent.borrow(), "hops": used_hops, "terminal":terminal.err().map(|e|e.code().to_owned())});
    }
    if mode == "terminal" {
        return terminal.err().map_or(Value::Null, |e| {
            let mut result: Value = e.data().map_or(Value::Null, |d| {
                serde_json_compat::from_str(&d.text()).unwrap()
            });
            if result.is_object() {
                result["terminal"] = json!(e.code());
                result["hops"] = json!(used_hops);
            }
            result
        });
    }
    diagnostic.map_or(Value::Null, |d|{
        let why = sdk::openapi(&d);
        let response = why.response().map(|r| {
            let mut facts = json!({"status":r.status(),"origin":r.origin(),"redirectOrigin":r.redirect_origin(),"contentLength":r.content_length()});
            if let Some(retry_after) = r.retry_after() {
                facts["retryAfter"] = json!(retry_after);
            }
            facts
        });
        let position = why.json_parse_position().map(|p|json!({"line":p.line,"byteColumn":p.byte_column}));
        json!({
            "message":why.to_string(), "class":why.class().map(|c|c.as_str()), "limit":why.limit(), "response":response,
            "code":why.refusal().map(|r|r.code()).or_else(||why.response_reason().map(|r|r.code())),
            "jsonParsePosition":position, "terminal": terminal.err().map(|e|e.code().to_owned()),
            "remedy":{"kind":why.remedy().kind(),"target":why.remedy().target()},
            "redirectNotSent":why.redirect_not_sent(), "transportDetail":why.transport_detail(),
            "hops":used_hops
        })
    })
}

// The challenge schema carries the required context for each alternative.
fn required_context(
    schema: &Value,
    path: &str,
    required: &mut serde_json_compat::Map<String, Value>,
) {
    if let Some(members) = schema.get("required") {
        required.insert(path.to_owned(), members.clone());
    }
    if let Some(properties) = schema["properties"].as_object() {
        for (name, child) in properties {
            required_context(child, &format!("{path}/properties/{name}"), required);
        }
    }
    if let Some(alternatives) = schema["oneOf"].as_array() {
        for (index, child) in alternatives.iter().enumerate() {
            required_context(child, &format!("{path}/oneOf/{index}"), required);
        }
    }
}

// A case with a centrally rendered repair must end with the same action
// as its structured remedy, including the exact pointer or setting.
fn rendered_action(remedy: &Value) -> String {
    let kind = remedy["kind"].as_str().unwrap();
    let pointer = !matches!(
        kind,
        "resource" | "implementationLimit" | "implementation" | "service"
    );
    let target = match remedy["target"].as_str().unwrap() {
        "" => "the root value".to_owned(),
        target if pointer => Value::from(target).to_string(),
        target => target.to_owned(),
    };
    let prefix = match kind {
        "description" => "Correct the description at",
        "sourceData" => "Correct source data at",
        "bindingData" => "Correct binding data at",
        "obiDocument" => "Correct the OBI document at",
        "input" => "Correct the invocation input at",
        "context" => "Set context at",
        "resource" => "Supply the resource at",
        "implementationLimit" => "Reduce the work or raise",
        "implementation" => "Use an implementation that supports",
        "service" => return format!("Check {target} with the service."),
        kind => panic!("no rendered repair rule for {kind}"),
    };
    format!("{prefix} {target}.")
}

#[tokio::test]
async fn each_catalogued_cause_names_the_action() {
    const PUBLIC_ROWS: usize = 765;
    let mut catalog = BTreeMap::new();
    for line in include_str!("fixtures/refusal_catalog.jsonl").lines() {
        let (number, name, code): (usize, String, String) =
            serde_json_compat::from_str(line).unwrap();
        assert!(
            catalog.insert(number, (name, code)).is_none(),
            "duplicate catalog row {number}"
        );
    }
    assert_eq!(catalog.len(), PUBLIC_ROWS);

    let mut failed = Vec::new();
    let mut count = 0;
    for line in include_str!("fixtures/refusal_replay.jsonl").lines() {
        let row: Value = serde_json_compat::from_str(line).unwrap();
        let (number, name, code): (usize, String, String) =
            serde_json_compat::from_value(row["catalog"].clone()).unwrap();
        assert_eq!(
            catalog.remove(&number),
            Some((name.clone(), code)),
            "invalid catalog row {number}"
        );
        count += 1;
        let expected = &row["expect"];
        let mut actual = observe(&row["case"], expected).await;
        if row["absent"] == true {
            if !actual.is_null() {
                failed.push(format!("row {number} {name}: unexpected notice {actual}"));
            }
            continue;
        }
        if expected.get("requiredContext").is_some() {
            let schema = &actual["schema"];
            assert!(
                schema.get("x-openbindings-openapi-remedy").is_none(),
                "row {number}"
            );
            let mut required = serde_json_compat::Map::new();
            required_context(schema, "", &mut required);
            actual["requiredContext"] = Value::Object(required);
        }
        let message = actual["message"].as_str().unwrap_or_default();
        if row["rendered"] == true {
            let remedy = expected
                .get("remedy")
                .unwrap_or(&expected["details"]["remedy"]);
            let suffix = rendered_action(remedy);
            if !message.ends_with(&suffix) {
                failed.push(format!(
                    "row {number} {name}: missing remedy suffix {suffix:?}"
                ));
            }
        }
        for fragment in row["deciding"].as_array().into_iter().flatten() {
            let fragment = fragment.as_str().unwrap();
            if !message.contains(fragment) {
                failed.push(format!(
                    "row {number} {name}: missing deciding evidence {fragment:?}"
                ));
            }
        }
        for fragment in row["notDeciding"].as_array().into_iter().flatten() {
            let fragment = fragment.as_str().unwrap();
            if message.contains(fragment) {
                failed.push(format!(
                    "row {number} {name}: unexpected advice {fragment:?}"
                ));
            }
        }
        for field in row["absentFields"].as_array().into_iter().flatten() {
            let field = field.as_str().unwrap();
            if let Some(value) = actual.get(field) {
                failed.push(format!("row {number} {name}: unexpected {field} {value}"));
            }
        }
        for (field, wanted) in expected.as_object().unwrap() {
            if actual.get(field) != Some(wanted) {
                failed.push(format!(
                    "row {number} {name}: {field} expected {wanted}, received {}",
                    actual[field]
                ));
            }
        }
    }
    assert_eq!(count, PUBLIC_ROWS);
    assert!(
        catalog.is_empty(),
        "missing cases for catalog rows {catalog:?}"
    );
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

// A source the adapter cannot admit stops a preflight, a prepared source's preflight and a
// call alike. Each stops with the admission's own refusal while it is live, and as cancelled
// once it is not.
fn oversized() -> (OpenApi, BindingRequest) {
    let api = json!({"openapi":"3.1.1","info":{"title":"Health","version":"1"},
        "servers":[{"url":"https://api.example"}],
        "paths":{"/health":{"get":{"responses":{"204":{"description":"ok"}}}}}});
    let binding = json!({"path":"/health","method":"get"});
    let data = sdk::source_data(&api, None);
    let request = sdk::request(openbindings_openapi::KIND_31, &data, &binding, None);
    let mut options = Options::default();
    options.source_bytes = 16;
    (OpenApi::new(options).unwrap(), request)
}

#[tokio::test]
async fn an_unadmitted_source_refuses_with_its_own_code_on_every_path() {
    let (provider, request) = oversized();
    let live = CancellationToken::new();
    let Ok(Preflight::Refused(refusal)) = sdk::checked_preflight(&provider, &request) else {
        panic!("the preflight is refused");
    };
    assert_eq!(refusal.code(), "source-limit");
    let source = request.interface.source(sdk::SOURCE).unwrap();
    let prepared = provider.prepare_source(source, &live);
    assert_eq!(prepared.error().unwrap().code(), "source-limit");
    let Ok(Preflight::Refused(refusal)) = prepared.preflight_details(sdk::BINDING, &live) else {
        panic!("the prepared source's preflight is refused");
    };
    assert_eq!(refusal.code(), "source-limit");
    match provider.call_result(&request, None).await {
        Ok(Call::Refused(refusal)) => assert_eq!(refusal.code(), "source-limit"),
        other => panic!("the call is refused, not {other:?}"),
    }
}

#[test]
fn a_cancelled_judgment_of_an_unadmitted_source_refuses_nothing() {
    let (provider, request) = oversized();
    let source = request.interface.source(sdk::SOURCE).unwrap();
    // Read while live, so the source's own refusal is kept for the later judgment.
    let prepared = provider.prepare_source(source, &CancellationToken::new());
    assert_eq!(prepared.error().unwrap().code(), "source-limit");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    // The binding has no expressions, so admission checks no cancellation and the kept
    // refusal reaches the cancelled judgment.
    let error = prepared
        .preflight_details(sdk::BINDING, &cancelled)
        .unwrap_err();
    assert_eq!(error.code(), InvocationError::cancelled().code());
}
