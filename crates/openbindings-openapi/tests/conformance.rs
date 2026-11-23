//! The OpenAPI kinds' conformance corpora, run against this adapter: the OpenAPI 3.1 kind's
//! corpus and the OpenAPI 3.0 kind's delta corpus.
//!
//! Each corpus is copied unchanged into its folder under `tests/fixtures/`
//! (`conformance/` for 3.1, `conformance-30/` for 3.0), whose `PROVENANCE.md` names the
//! specification commit it comes from. Every request and response vector is invoked through
//! the SDK's checked binding invoker, with a scripted transport that records each request the
//! adapter sends and plays the vector's responses in order. Each candidate identifier a
//! vector's OBI names as a source kind selects this adapter's private kind for the same
//! OpenAPI line: `openbindings.openapi-3.1@1` the 3.1 kind and `openbindings.openapi-3.0@1`
//! the 3.0 kind.
//!
//! Each vector ends in one of three classes:
//!
//! - **passed**: the same requests under the corpus's request equality (the 3.1 kind's
//!   section 9.9), and the same values and outcome where the vector states them;
//! - **profile**: the adapter refused before sending where the specification sends a request
//!   or reaches another outcome. Conformance allows any refusal before the first request;
//! - **failed**: anything else, such as a different request, a request where the
//!   specification refuses, or a different value or outcome.
//!
//! Every vector that does not pass is listed with its reason in its corpus's
//! `COVERAGE.txt`, so a change in coverage shows in review. The test fails on any failed
//! vector that file does not account for, and on any difference from it. A line whose reason
//! begins `needs client change:` records a vector that needs a change to the HTTP client this
//! adapter builds on; it counts as profile whether the vector is refused or still differs.
//! Run with `CONFORMANCE_BLESS=1` to rewrite the files; notes after ` -- ` on an unchanged
//! line are kept.
#[path = "support/sdk.rs"]
mod sdk;

use dynamic_openapi_client::{
    Cancellation, Diagnostic, Header, Outcome,
    diagnostics::Code,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ReplayPolicy,
        ResponseInput, TransportResult, UploadState,
    },
};
use openbindings::{JsonKind, JsonRef, JsonValue};
use openbindings_invocation::{
    BindingInvokerExt, BindingRequest, CancellationToken, Context, InvocationError, OutputEvent,
};
use openbindings_openapi::{KIND_30, KIND_31, OpenApi, Options, ResourceInput};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write as _,
    pin::Pin,
    rc::Rc,
    sync::Arc,
};

/// One corpus: its vectors and the coverage file recording those this adapter does not pass.
struct Corpus {
    name: &'static str,
    requests: &'static str,
    responses: &'static str,
    coverage: &'static str,
    coverage_path: &'static str,
}
/// The OpenAPI 3.1 kind's corpus.
const CORPUS_31: Corpus = Corpus {
    name: "OpenAPI 3.1",
    requests: include_str!("fixtures/conformance/requests.json"),
    responses: include_str!("fixtures/conformance/responses.json"),
    coverage: include_str!("fixtures/conformance/COVERAGE.txt"),
    coverage_path: concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/conformance/COVERAGE.txt"
    ),
};
/// The OpenAPI 3.0 kind's delta corpus.
const CORPUS_30: Corpus = Corpus {
    name: "OpenAPI 3.0",
    requests: include_str!("fixtures/conformance-30/requests.json"),
    responses: include_str!("fixtures/conformance-30/responses.json"),
    coverage: include_str!("fixtures/conformance-30/COVERAGE.txt"),
    coverage_path: concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/conformance-30/COVERAGE.txt"
    ),
};
/// Each candidate identifier, as a JSON string, with this adapter's kind for the same
/// OpenAPI line.
const CANDIDATES: [(&str, &str); 2] = [
    ("\"openbindings.openapi-3.1@1\"", KIND_31),
    ("\"openbindings.openapi-3.0@1\"", KIND_30),
];
/// The vector's OBI with each candidate identifier replaced by this adapter's kind for its
/// OpenAPI line, or why it cannot be: a candidate identifier anywhere but a source's kind.
fn translated(vector: JsonRef<'_>) -> Result<String, String> {
    let obi = vector.get("obi").unwrap();
    let sources = obi
        .get("sources")
        .and_then(|s| s.members())
        .map_or(0, Iterator::count);
    let mut text = obi.text().to_owned();
    let named: usize = CANDIDATES
        .iter()
        .map(|(candidate, _)| text.matches(candidate).count())
        .sum();
    if named != sources {
        return Err("the OBI names a candidate identifier outside a source kind".into());
    }
    for (candidate, kind) in CANDIDATES {
        text = text.replace(candidate, &serde_json_compat::to_string(kind).unwrap());
    }
    Ok(text)
}
/// The binding every vector invokes.
const BINDING: &str = "call.api";

/// The octets a host with the vector's `contentDecoders` delivers after removing the codings,
/// with the coded octets they come from. Computed once with zlib from each vector's
/// `bodyHex`; the coded octets are checked so a changed vector cannot keep a stale entry.
const HOST_DECODED: &[(&str, &str, &[u8])] = &[
    (
        "S061",
        "789c93efe6600001a6ffc6864c0c1d1b548c98803c002b5303aa",
        b"42",
    ),
    ("S062", "1f8b08000000000002ff03000000000000000000", b""),
    ("S068", "1f8b08000000000002ff330400b7efdc8301000000", b"1"),
];

/// One response a vector scripts.
#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    complete: bool,
    observable: bool,
    abandon: bool,
}

/// One request as the transport received it.
#[derive(Clone, Debug)]
struct Sent {
    method: String,
    target: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    /// Whether input had closed when the request reached the transport.
    after_close: bool,
}

/// The scripted host of one vector.
#[derive(Default)]
struct Host {
    replies: RefCell<VecDeque<Reply>>,
    sent: RefCell<Vec<Sent>>,
    closed: Cell<bool>,
    /// Targets the host's destination policy refuses before any I/O.
    denied: Vec<String>,
    /// Octets the host delivers in place of each scripted body, its codings removed.
    decoded: Option<Vec<u8>>,
    /// Whether the host may resend a request without reporting whether it did.
    may_resend: bool,
}

fn transport(
    host: Rc<Host>,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let host = host.clone();
        Box::pin(async move {
            if host.denied.iter().any(|url| url == request.target()) {
                return Outcome::not_dispatched(
                    Diagnostic::new(Code::TransportFailure),
                    false,
                    None,
                );
            }
            let recorder = host.clone();
            let capabilities = HostCapabilities {
                no_retries: !host.may_resend,
                ..HostCapabilities::programmable()
            };
            let policy = if host.may_resend {
                ReplayPolicy::AllowHostManaged
            } else {
                ReplayPolicy::RequireNoReplay
            };
            request
                .invoke_with_replay(
                    cancellation,
                    &capabilities,
                    policy,
                    move |wire, _| async move {
                        recorder.sent.borrow_mut().push(Sent {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
                            headers: wire
                                .headers()
                                .iter()
                                .map(|h| (h.name().to_ascii_lowercase(), h.value().to_vec()))
                                .collect(),
                            body: wire.body().map(|b| b.to_vec()).unwrap_or_default(),
                            after_close: recorder.closed.get(),
                        });
                        let reply = recorder.replies.borrow_mut().pop_front();
                        answer(reply, recorder.decoded.as_deref())
                    },
                )
                .await
        })
    }
}

/// The host's result for a scripted reply. Without one, the observation is complete and an
/// empty 204 ends the exchange.
fn answer(reply: Option<Reply>, decoded: Option<&[u8]>) -> TransportResult {
    let Some(reply) = reply else {
        let mut response = ResponseInput::new(
            204,
            vec![],
            Arc::from([]),
            BodyState::Complete,
            Provenance::Wire,
        );
        response.header_delivery = HeaderDelivery::Complete;
        return TransportResult {
            response: Some(response),
            upload: UploadState::Complete,
            error_detail: None,
        };
    };
    if reply.abandon {
        return TransportResult {
            response: None,
            upload: UploadState::Unknown,
            error_detail: Some("abandoned".into()),
        };
    }
    let (body, provenance) = match decoded {
        Some(octets) => (octets.to_vec(), Provenance::Decoded),
        None => (reply.body, Provenance::Wire),
    };
    let (status, headers) = if reply.observable {
        (
            reply.status,
            reply
                .headers
                .iter()
                .map(|(name, value)| Header::new(name.clone(), value))
                .collect(),
        )
    } else {
        (0, vec![])
    };
    let mut response = ResponseInput::new(
        status,
        headers,
        Arc::from(body),
        if reply.complete {
            BodyState::Complete
        } else {
            BodyState::Truncated
        },
        provenance,
    );
    response.opaque_redirect = !reply.observable;
    response.header_delivery = if reply.observable {
        HeaderDelivery::Complete
    } else {
        HeaderDelivery::Unspecified
    };
    TransportResult {
        response: Some(response),
        upload: UploadState::Complete,
        error_detail: None,
    }
}

/// A field value's octets: each character U+0000 to U+00FF as the octet of that number.
fn octets(text: &str) -> Vec<u8> {
    if text.chars().all(|c| u32::from(c) <= 0xFF) {
        text.chars().map(|c| u32::from(c) as u8).collect()
    } else {
        text.as_bytes().to_vec()
    }
}
fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}
fn string<'a>(value: JsonRef<'a>, name: &str) -> Option<&'a str> {
    value.get(name).and_then(|v| v.as_str())
}
fn boolean(value: JsonRef<'_>, name: &str, default: bool) -> bool {
    value.get(name).and_then(|v| v.as_bool()).unwrap_or(default)
}
fn headers(value: JsonRef<'_>) -> Vec<(String, Vec<u8>)> {
    value
        .get("headers")
        .and_then(|h| h.elements())
        .into_iter()
        .flatten()
        .map(|line| {
            let mut fields = line.elements().unwrap();
            let name = fields.next().unwrap().as_str().unwrap();
            let value = fields.next().unwrap().as_str().unwrap();
            (name.to_owned(), octets(value))
        })
        .collect()
}
fn reply(value: JsonRef<'_>) -> Reply {
    Reply {
        status: value.get("status").unwrap().text().parse().unwrap(),
        headers: headers(value),
        body: hex(string(value, "bodyHex").unwrap_or("")),
        complete: boolean(value, "complete", true),
        observable: boolean(value, "observable", true),
        abandon: string(value, "end") == Some("abandon"),
    }
}

/// The provider's options for a vector: the host's redirect ceiling and description size
/// ceiling, and each resource the vector supplies with a complete `200` as a copy the host
/// holds for its URI, which counts as a reading of it. This implementation never retrieves.
fn options(vector: JsonRef<'_>) -> Options {
    let mut options = Options::default();
    if let Some(fixtures) = vector.get("host") {
        if let Some(limit) = fixtures.get("redirectLimit") {
            options.limits.redirects = limit.text().parse().unwrap();
        }
        if let Some(limit) = fixtures.get("maxDescriptionBytes") {
            options.source_bytes = limit.text().parse().unwrap();
        }
    }
    let denied: Vec<&str> = vector
        .get("host")
        .and_then(|h| h.get("deniedResolvedUrls"))
        .and_then(|d| d.elements())
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str())
        .collect();
    for resource in vector
        .get("resources")
        .and_then(|r| r.members())
        .into_iter()
        .flatten()
    {
        let uri = resource.name.as_str().unwrap();
        let reply = reply(resource.value);
        if reply.status == 200 && reply.complete && !denied.contains(&uri) {
            options
                .resources
                .push(ResourceInput::at(uri, reply.body).expect("a resource identity"));
        }
    }
    options
}

/// What one invocation did.
struct Run {
    sent: Vec<Sent>,
    values: Vec<JsonValue>,
    terminal: Result<(), InvocationError>,
}

async fn invoke(vector: JsonRef<'_>) -> Result<Run, String> {
    let obi = translated(vector)?;
    let document = openbindings::Document::parse(&obi)
        .map_err(|_| "the OBI does not parse".to_owned())?
        .validate()
        .map_err(|_| "the OBI does not validate".to_owned())?
        .conformant()
        .ok_or_else(|| "the OBI is not conformant".to_owned())?;
    let context = vector.get("context").unwrap().to_owned();
    let context = Context::try_from(context).map_err(|_| "the context is not admitted")?;
    let request = BindingRequest::new(document, BINDING).with_context(context);

    let fixtures = vector.get("host");
    let options = options(vector);
    let mut host = Host::default();
    if let Some(fixtures) = fixtures {
        host.may_resend = boolean(fixtures, "mayResendUnreported", false);
        host.denied = fixtures
            .get("deniedResolvedUrls")
            .and_then(|d| d.elements())
            .into_iter()
            .flatten()
            .map(|u| u.as_str().unwrap().to_owned())
            .collect();
        // A host removes the codings it has decoders for; a coding outside its list cannot
        // be removed, so the host delivers the octets as received.
        if let Some(decoders) = fixtures.get("contentDecoders") {
            let decoders: Vec<String> = decoders
                .elements()
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_str().map(str::to_ascii_lowercase))
                .collect();
            let first = vector
                .get("responses")
                .and_then(|r| r.elements())
                .and_then(|mut r| r.next())
                .map(reply)
                .ok_or("content decoders without a response")?;
            let removable = first
                .headers
                .iter()
                .filter(|(n, _)| n.eq_ignore_ascii_case("content-encoding"))
                .flat_map(|(_, v)| {
                    String::from_utf8_lossy(v)
                        .split(',')
                        .map(|c| c.trim().to_ascii_lowercase())
                        .collect::<Vec<_>>()
                })
                .filter(|c| !c.is_empty() && c != "identity")
                .all(|c| decoders.contains(&c));
            if removable {
                let id = string(vector, "id").unwrap();
                let (_, coded, decoded) = HOST_DECODED
                    .iter()
                    .find(|(vector, ..)| *vector == id)
                    .ok_or("no decoded octets for this vector's content decoders")?;
                if hex(coded) != first.body {
                    return Err("the decoded octets are stale for this vector's content".into());
                }
                host.decoded = Some(decoded.to_vec());
            }
        }
    }
    host.replies = RefCell::new(
        vector
            .get("responses")
            .and_then(|r| r.elements())
            .into_iter()
            .flatten()
            .map(reply)
            .collect(),
    );
    let host = Rc::new(host);
    let provider = OpenApi::new(options)
        .map_err(|e| format!("options refused: {}", e.code()))?
        .with_transport(transport(host.clone()));
    let inputs: Vec<JsonValue> = vector
        .get("inputEvents")
        .and_then(|e| e.elements())
        .into_iter()
        .flatten()
        .filter_map(|event| string(event, "valueJson"))
        .map(|text| JsonValue::parse(text).unwrap())
        .collect();
    let call = provider
        .invoke(request, CancellationToken::new())
        .map_err(|_| "the request is not admitted".to_owned())?;
    let (mut input, mut output) = call.split();
    let sending = async {
        for value in inputs {
            if input.send(value).await.is_err() {
                break;
            }
        }
        host.closed.set(true);
        input.close();
    };
    let receiving = async {
        let mut values = vec![];
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Output(value) => values.push(value),
                OutputEvent::Complete => return (values, Ok(())),
                OutputEvent::Error(error) => return (values, Err(error)),
                _ => {}
            }
        }
        (values, Err(InvocationError::transport_closed()))
    };
    let (values, terminal) = tokio::join!(sending, receiving).1;
    let sent = host.sent.borrow().clone();
    Ok(Run {
        sent,
        values,
        terminal,
    })
}

/// A target URL with each percent-encoded triple's hexadecimal digits in uppercase.
fn target_key(target: &str) -> String {
    let bytes = target.as_bytes();
    let mut out = String::with_capacity(target.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push('%');
            out.push(bytes[i + 1].to_ascii_uppercase() as char);
            out.push(bytes[i + 2].to_ascii_uppercase() as char);
            i += 3;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Header names request equality leaves out, unless a parameter or credential supplies them.
const UNCOMPARED: [&str; 7] = [
    "accept-encoding",
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "te",
    "user-agent",
];
/// The `User-Agent` the corpus renders when no parameter or credential supplies one.
const CORPUS_AGENT: &[u8] = b"Corpus/1";

/// A media type's lowercase type and subtype, and its `boundary` parameter.
fn media(value: &[u8]) -> Option<(String, Option<String>)> {
    let text = std::str::from_utf8(value).ok()?;
    let mut parts = text.split(';');
    let essence = parts.next()?.trim().to_ascii_lowercase();
    let boundary = parts.find_map(|p| {
        let (name, value) = p.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"').to_owned())
    });
    Some((essence, boundary))
}
fn json_media(essence: &str) -> bool {
    essence == "application/json" || essence.ends_with("+json")
}

/// The headers request equality compares, as a sorted multiset of lowercase name and value.
fn compared_headers(headers: &[(String, Vec<u8>)], agent_supplied: bool) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = headers
        .iter()
        .map(|(n, v)| (n.to_ascii_lowercase(), v.clone()))
        .filter(|(n, _)| !UNCOMPARED.contains(&n.as_str()) || (n == "user-agent" && agent_supplied))
        .map(|(n, v)| {
            // A multipart `Content-Type` compares without its boundary.
            if n == "content-type"
                && media(&v).is_some_and(|(essence, _)| essence == "multipart/form-data")
            {
                (n, b"multipart/form-data".to_vec())
            } else {
                (n, v)
            }
        })
        .collect();
    out.sort();
    out
}

/// The parts of `multipart/form-data` content: each part's header lines and content.
/// One header field line: its lowercase name and its value.
type Field = (String, Vec<u8>);
/// One multipart part: its header lines and its content.
type Part = (Vec<Field>, Vec<u8>);
fn parts(body: &[u8], boundary: &str) -> Option<Vec<Part>> {
    let delimiter = format!("--{boundary}").into_bytes();
    let find = |from: usize| {
        body[from..]
            .windows(delimiter.len())
            .position(|w| w == delimiter.as_slice())
            .map(|p| p + from)
    };
    let mut at = find(0)? + delimiter.len();
    let mut out = vec![];
    loop {
        if body[at..].starts_with(b"--") {
            return Some(out);
        }
        at += 2; // CRLF after the delimiter
        let next = find(at)?;
        let part = &body[at..next.checked_sub(2)?];
        let split = part.windows(4).position(|w| w == b"\r\n\r\n")?;
        let headers = part[..split]
            .split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|line| {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let colon = line.iter().position(|&b| b == b':').unwrap_or(line.len());
                (
                    String::from_utf8_lossy(&line[..colon]).to_ascii_lowercase(),
                    line.get(colon + 1..)
                        .unwrap_or_default()
                        .trim_ascii()
                        .to_vec(),
                )
            })
            .collect();
        out.push((headers, part[split + 4..].to_vec()));
        at = next + delimiter.len();
    }
}

/// Why `sent` is not the request `expected` describes under request equality, or `None`.
fn differs(sent: &Sent, expected: JsonRef<'_>) -> Option<String> {
    let method = string(expected, "method").unwrap();
    if sent.method != method {
        return Some(format!("method {} where {method} is expected", sent.method));
    }
    let target = string(expected, "targetUri").unwrap();
    if target_key(&sent.target) != target_key(target) {
        return Some(format!("target {} where {target} is expected", sent.target));
    }
    let wanted = headers(expected);
    let agent_supplied = wanted
        .iter()
        .any(|(n, v)| n.eq_ignore_ascii_case("user-agent") && v != CORPUS_AGENT);
    let (have, want) = (
        compared_headers(&sent.headers, agent_supplied),
        compared_headers(&wanted, agent_supplied),
    );
    if have != want {
        let show = |h: &[(String, Vec<u8>)]| {
            h.iter()
                .map(|(n, v)| format!("{n}: {}", String::from_utf8_lossy(v)))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        return Some(format!(
            "header fields [{}] where [{}] are expected",
            show(&have),
            show(&want)
        ));
    }
    let body = hex(string(expected, "bodyHex").unwrap_or(""));
    let content_type = wanted
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
        .and_then(|(_, v)| media(v));
    let same = match &content_type {
        Some((essence, _)) if json_media(essence) => {
            match (
                JsonValue::parse(&sent.body[..]),
                JsonValue::parse(&body[..]),
            ) {
                (Ok(a), Ok(b)) => a.semantic_eq(&b) == Some(true),
                _ => sent.body == body,
            }
        }
        Some((essence, Some(boundary))) if essence == "multipart/form-data" => {
            let actual = sent
                .headers
                .iter()
                .find(|(n, _)| n == "content-type")
                .and_then(|(_, v)| media(v))
                .and_then(|(_, b)| b);
            match actual {
                Some(actual) => {
                    parts(&sent.body, &actual).is_some()
                        && parts(&sent.body, &actual) == parts(&body, boundary)
                }
                None => false,
            }
        }
        _ => sent.body == body,
    };
    (!same).then(|| {
        format!(
            "content {:?} where {:?} is expected",
            String::from_utf8_lossy(&sent.body),
            String::from_utf8_lossy(&body)
        )
    })
}

/// The class a vector ends in.
#[derive(Debug, PartialEq, Eq)]
enum Class {
    Passed,
    /// Refused before sending; the adapter's reason.
    Profile(String),
    /// Why the vector failed.
    Failed(String),
}

/// The outcome a vector states, as the binding invoker realizes it: the code of an
/// unsuccessful completion, or `None` for success.
fn expected_code(expected: JsonRef<'_>) -> Option<String> {
    match string(expected, "outcome").unwrap() {
        "success" => None,
        "refused" => Some("ERR_REFUSED".into()),
        "contextRequired" => Some("CONTEXT_REQUIRED".into()),
        "exchangeFailure" => Some("ERR_EXECUTION_FAILED".into()),
        "cancelled" => Some("ERR_CANCELLED".into()),
        _ => Some(string(expected, "code").unwrap().to_owned()),
    }
}

/// Why a challenge does not describe what `requires` says will proceed, or `None`.
fn requirement_differs(
    requires: Option<JsonRef<'_>>,
    error: &InvocationError,
    vector: JsonRef<'_>,
) -> Option<String> {
    let challenge = sdk::challenge(error);
    let text = challenge.to_string();
    let requires = requires?;
    let names = |list: JsonRef<'_>| -> Vec<String> {
        list.elements()
            .into_iter()
            .flatten()
            .map(|n| n.as_str().unwrap().to_owned())
            .collect()
    };
    let alternatives = sdk::alternatives(&challenge);
    if let Some(server) = requires.get("server") {
        if boolean(server, "requireBaseUrl", false)
            && !(sdk::base_url_offered(&challenge) && sdk::server_choices(&challenge).is_empty())
        {
            return Some("the challenge does not ask for server.baseUrl alone".into());
        }
        if boolean(server, "allowBaseUrl", false) && !sdk::base_url_offered(&challenge) {
            return Some("the challenge does not accept server.baseUrl".into());
        }
        if let Some(urls) = server.get("declaredUrls") {
            let mut want = names(urls);
            want.sort();
            let mut have = sdk::server_choices(&challenge);
            have.sort();
            if want != have {
                return Some(format!(
                    "server choices {have:?} where {want:?} are expected"
                ));
            }
        }
        if let Some(variables) = server.get("requireVariables") {
            for name in names(variables) {
                if !text.contains(&format!("\"{name}\"")) {
                    return Some(format!("the challenge does not ask for variable {name}"));
                }
            }
        }
    }
    if let Some(origin) = string(requires, "credentialOrigin") {
        for alternative in &alternatives {
            if let Some(have) = sdk::credential_origin(alternative)
                && have != origin
            {
                return Some(format!("credentials for {have} where {origin} is expected"));
            }
        }
    }
    if let Some(choices) = requires.get("securityChoices") {
        let mut want: Vec<Vec<String>> = choices
            .elements()
            .unwrap()
            .map(|c| {
                let mut c = names(c);
                c.sort();
                c
            })
            .collect();
        want.sort();
        let mut have: Vec<Vec<String>> = alternatives
            .iter()
            .map(|a| {
                let mut c = sdk::selected(a);
                c.sort();
                c
            })
            .collect();
        have.sort();
        if want != have {
            return Some(format!(
                "security choices {have:?} where {want:?} are expected"
            ));
        }
    }
    if let Some(schemes) = requires.get("credentialSchemes") {
        let want: BTreeSet<String> = names(schemes).into_iter().collect();
        let have: BTreeSet<String> = alternatives.iter().flat_map(sdk::credentials).collect();
        if want != have {
            return Some(format!("credentials {have:?} where {want:?} are expected"));
        }
    }
    if let Some(retained) = requires.get("retainSecurity") {
        let mut want = names(retained);
        want.sort();
        for alternative in &alternatives {
            let mut have = sdk::selected(alternative);
            have.sort();
            if have != want {
                return Some(format!("security {have:?} where {want:?} is kept"));
            }
        }
    }
    // Nothing from a response, and no credential, reaches the challenge.
    if !boolean(requires, "responseDerivedData", true) {
        for reply in vector
            .get("responses")
            .and_then(|r| r.elements())
            .into_iter()
            .flatten()
        {
            let reply = self::reply(reply);
            let mut texts: Vec<String> = reply
                .headers
                .iter()
                .filter(|(n, _)| !n.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
                .collect();
            texts.push(String::from_utf8_lossy(&reply.body).into_owned());
            for item in texts.iter().filter(|t| t.len() >= 4) {
                if text.contains(item.as_str()) {
                    return Some("the challenge carries response text".into());
                }
            }
        }
    }
    if !boolean(requires, "credentialDerivedData", true) {
        let credentials = vector.get("context").and_then(|c| c.get("credentials"));
        for origin in credentials.and_then(|c| c.members()).into_iter().flatten() {
            for credential in origin.value.members().into_iter().flatten() {
                if let Some(secret) = credential.value.as_str()
                    && secret.len() >= 4
                    && text.contains(secret)
                {
                    return Some("the challenge carries a credential".into());
                }
            }
        }
    }
    None
}

/// The values a successful vector expects, or the expected outcome's difference.
fn compare_terminal(run: &Run, expected: JsonRef<'_>, vector: JsonRef<'_>) -> Option<String> {
    let want = expected_code(expected);
    let have = run.terminal.as_ref().err().map(|e| e.code().to_owned());
    if want != have {
        return Some(format!(
            "outcome {} where {} is expected",
            have.as_deref().unwrap_or("success"),
            want.as_deref().unwrap_or("success")
        ));
    }
    if let Err(error) = &run.terminal
        && error.code() == "CONTEXT_REQUIRED"
        && let Some(why) = requirement_differs(expected.get("requires"), error, vector)
    {
        return Some(why);
    }
    let values: Vec<JsonValue> = expected
        .get("valuesJson")
        .and_then(|v| v.elements())
        .into_iter()
        .flatten()
        .map(|v| JsonValue::parse(v.as_str().unwrap()).unwrap())
        .collect();
    if values.len() != run.values.len()
        || values
            .iter()
            .zip(&run.values)
            .any(|(a, b)| a.semantic_eq(b) != Some(true))
    {
        return Some(format!(
            "values {:?} where {:?} are expected",
            run.values.iter().map(|v| v.text()).collect::<Vec<_>>(),
            values.iter().map(|v| v.text()).collect::<Vec<_>>()
        ));
    }
    None
}

fn refused_before_sending(run: &Run) -> bool {
    run.sent.is_empty()
        && run
            .terminal
            .as_ref()
            .is_err_and(|e| e.code() == "ERR_REFUSED")
}

/// The class of a request vector.
fn request_class(vector: JsonRef<'_>, run: &Run) -> Result<(), String> {
    let expected = vector.get("expected").unwrap();
    let requests: Vec<JsonRef<'_>> = expected
        .get("operationRequests")
        .and_then(|r| r.elements())
        .into_iter()
        .flatten()
        .collect();
    if run.sent.iter().any(|s| !s.after_close) {
        return Err("a request was sent before input closed".into());
    }
    if run.sent.len() != requests.len() {
        return Err(format!(
            "{} requests sent where {} are expected",
            run.sent.len(),
            requests.len()
        ));
    }
    for (index, (sent, wanted)) in run.sent.iter().zip(&requests).enumerate() {
        if let Some(why) = differs(sent, *wanted) {
            return Err(format!("request {}: {why}", index + 1));
        }
    }
    if let Some(fields) = vector.get("fieldAssertions") {
        for field in fields.members().into_iter().flatten() {
            let name = field.name.as_str().unwrap().to_ascii_lowercase();
            let value = octets(field.value.as_str().unwrap());
            if !run
                .sent
                .iter()
                .all(|s| s.headers.iter().any(|(n, v)| *n == name && *v == value))
            {
                return Err(format!("the field {name} is not placed as required"));
            }
        }
    }
    if let Some(terminal) = expected.get("terminal")
        && let Some(why) = compare_terminal(run, terminal, vector)
    {
        return Err(why);
    }
    Ok(())
}

/// The class of a response vector.
fn response_class(vector: JsonRef<'_>, run: &Run) -> Result<(), String> {
    let expected = vector.get("expected").unwrap();
    if run.sent.iter().any(|s| !s.after_close) {
        return Err("a request was sent before input closed".into());
    }
    if let Some(count) = vector.get("expectedRequestsSent") {
        let count: usize = count.text().parse().unwrap();
        if run.sent.len() != count {
            return Err(format!(
                "{} requests sent where {count} are expected",
                run.sent.len()
            ));
        }
    }
    // A host that cannot hold the exact number is not this implementation, which can: the
    // number's primary rule applies instead, success with its exact value.
    if vector
        .get("host")
        .is_some_and(|h| h.get("exactNumberUnavailable").is_some())
    {
        let body = vector
            .get("responses")
            .and_then(|r| r.elements())
            .and_then(|mut r| r.next())
            .map(reply)
            .unwrap()
            .body;
        let exact = JsonValue::parse(&body[..]).unwrap();
        return match (&run.terminal, run.values.as_slice()) {
            (Ok(()), [value]) if value.semantic_eq(&exact) == Some(true) => Ok(()),
            _ => Err("the exact number is not kept".into()),
        };
    }
    compare_terminal(run, expected, vector).map_or(Ok(()), Err)
}

/// Classify one vector.
async fn classify(vector: JsonRef<'_>, requests: bool) -> Class {
    let run = match invoke(vector).await {
        Ok(run) => run,
        Err(why) => return Class::Failed(why),
    };
    let checked = if requests {
        request_class(vector, &run)
    } else {
        response_class(vector, &run)
    };
    match checked {
        Ok(()) => Class::Passed,
        Err(_) if refused_before_sending(&run) => Class::Profile(reason(vector).await),
        Err(why) => Class::Failed(why),
    }
}

/// The adapter's own reason for refusing the vector's binding, where it states one: a source
/// check's rejection code, or the code a pull reports for the binding or its target. A
/// binding the adapter can act on was refused at call time, which carries no code.
async fn reason(vector: JsonRef<'_>) -> String {
    use openbindings_kind_description::{
        CheckFailure, CheckSourceRequest, KindError, SourceCheckerExt,
    };
    let Ok(obi) = translated(vector) else {
        return "obi".into();
    };
    // The kind this adapter reads the vector's source under.
    let kind = vector
        .get("obi")
        .and_then(|o| o.at("/sources/api/kind"))
        .and_then(|k| k.as_str())
        .and_then(|candidate| {
            CANDIDATES
                .iter()
                .find(|(c, _)| c.trim_matches('"') == candidate)
                .map(|(_, kind)| *kind)
        })
        .unwrap_or(KIND_31);
    let Ok(document) = openbindings::Document::parse(&obi)
        .map_err(drop)
        .and_then(|d| d.validate().map_err(drop))
        .and_then(|d| d.conformant().ok_or(()))
    else {
        return "obi".into();
    };
    let provider = OpenApi::new(options(vector)).unwrap();
    let data = vector
        .get("obi")
        .and_then(|o| o.at("/sources/api/data"))
        .map(|d| d.to_owned());
    let check = CheckSourceRequest::new(kind, data, None).unwrap();
    match provider.check_source(check, CancellationToken::new()).await {
        Err(KindError::Provider(CheckFailure::Rejected(rejection))) => {
            return short(rejection.code().as_str().unwrap());
        }
        Err(KindError::Provider(CheckFailure::Operational(error))) => {
            return error.code().to_owned();
        }
        Err(_) => return "source-check".into(),
        Ok(_) => {}
    }
    // The binding's own report entry names what the adapter cannot act on in its data: an
    // expression, data not valid under the kind, or a target the source does not have.
    let Ok((result, _)) = sdk::pull(&provider, document, "api").await else {
        return "pull".into();
    };
    let report = sdk::result_json(&result)["report"].clone();
    let entry = report["existing"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["binding"] == BINDING)
        .and_then(|e| e["reasonCode"].as_str().map(short));
    if let Some(code) = entry.filter(|code| {
        matches!(
            code.as_str(),
            "adaptation-unimplemented"
                | "binding-data-invalid"
                | "binding-data-unrecognized"
                | "target-absent"
        )
    }) {
        return code;
    }
    // Otherwise the target's own: a pull of the source alone omits a target it cannot
    // represent, with the reason.
    let Some(target) = vector
        .get("obi")
        .and_then(|o| o.at("/bindings/call.api/data"))
        .and_then(|d| Some((string(d, "path")?, string(d, "method")?)))
    else {
        return "call".into();
    };
    let pointer = format!(
        "/paths/{}/{}",
        target.0.replace('~', "~0").replace('/', "~1"),
        target.1
    );
    let data = vector
        .get("obi")
        .and_then(|o| o.at("/sources/api/data"))
        .unwrap()
        .text()
        .to_owned();
    let alone = sdk::pulled(&provider, kind, &data).await;
    sdk::omissions(&alone)
        .into_iter()
        .find(|(at, ..)| *at == pointer)
        .map(|(_, _, code)| short(&code))
        // A request media type a pull cannot choose never stops a call whose binding names
        // one, so that code says why the target is not offered, not why the call was refused.
        .filter(|code| !PROJECTION_ONLY.contains(&code.as_str()))
        .unwrap_or_else(|| "call".into())
}
/// The pull codes that concern only how a target is offered.
const PROJECTION_ONLY: [&str; 1] = ["request-media-unchosen"];
fn short(code: &str) -> String {
    code.strip_prefix("openbindings.openapi.")
        .unwrap_or(code)
        .to_owned()
}

/// One line of the coverage file: the vector, its class, the adapter's reason, and a note.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    id: String,
    class: String,
    reason: String,
    note: String,
}
impl Line {
    fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (head, note) = line.split_once(" -- ").unwrap_or((line, ""));
        let mut fields = head.splitn(3, ' ');
        Some(Self {
            id: fields.next()?.to_owned(),
            class: fields.next()?.to_owned(),
            reason: fields.next().unwrap_or("").trim().to_owned(),
            note: note.trim().to_owned(),
        })
    }
    fn render(&self) -> String {
        let mut out = format!("{} {} {}", self.id, self.class, self.reason);
        if !self.note.is_empty() {
            let _ = write!(out, " -- {}", self.note);
        }
        out
    }
}
const CLIENT_CHANGE: &str = "needs client change:";

/// Run one corpus and compare what it does with its coverage file.
async fn run(corpus: &Corpus) {
    let recorded: BTreeMap<String, Line> = corpus
        .coverage
        .lines()
        .filter_map(Line::parse)
        .map(|l| (l.id.clone(), l))
        .collect();
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let (mut passed, mut profile, mut failed) = (0, 0, 0);
    for (file, requests) in [(corpus.requests, true), (corpus.responses, false)] {
        let vectors = JsonValue::parse(file).unwrap();
        for vector in vectors.view().elements().unwrap() {
            let id = string(vector, "id").unwrap().to_owned();
            let class = classify(vector, requests).await;
            let old = recorded.get(&id);
            let line = match &class {
                Class::Passed => {
                    passed += 1;
                    if old.is_some() {
                        problems.push(format!("{id} now passes"));
                    }
                    continue;
                }
                Class::Profile(_)
                    if old.is_some_and(|old| old.reason.starts_with(CLIENT_CHANGE)) =>
                {
                    profile += 1;
                    old.unwrap().clone()
                }
                Class::Profile(reason) => {
                    profile += 1;
                    Line {
                        id: id.clone(),
                        class: "profile".into(),
                        reason: reason.clone(),
                        note: old
                            .filter(|o| o.class == "profile" && o.reason == *reason)
                            .map(|o| o.note.clone())
                            .unwrap_or_default(),
                    }
                }
                Class::Failed(why) => match old {
                    // A vector that needs a client change counts as profile.
                    Some(old) if old.reason.starts_with(CLIENT_CHANGE) => {
                        profile += 1;
                        old.clone()
                    }
                    _ => {
                        failed += 1;
                        problems.push(format!("{id} failed: {why}"));
                        Line {
                            id: id.clone(),
                            class: "failed".into(),
                            reason: why.replace('\n', " "),
                            note: String::new(),
                        }
                    }
                },
            };
            match old {
                Some(old) if old.class == line.class && old.reason == line.reason => {}
                Some(old) => problems.push(format!(
                    "{id} is `{}` where the coverage file has `{}`",
                    line.render(),
                    old.render()
                )),
                None => problems.push(format!("{id} is new: `{}`", line.render())),
            }
            if line.class == "profile" && line.reason == "call" && line.note.is_empty() {
                problems.push(format!("{id} is refused at call time without a note"));
            }
            lines.push(line);
        }
    }
    let seen: BTreeSet<&str> = lines.iter().map(|l| l.id.as_str()).collect();
    for id in recorded.keys() {
        if !seen.contains(id.as_str()) && !problems.iter().any(|p| p.starts_with(id.as_str())) {
            problems.push(format!(
                "{id} is in the coverage file but not in the corpus"
            ));
        }
    }
    println!(
        "{} conformance corpus: {passed} passed, {profile} profile, {failed} failed",
        corpus.name
    );
    if std::env::var_os("CONFORMANCE_BLESS").is_some() {
        let mut text = String::from(
            "# The conformance corpus vectors this adapter does not pass, one per line:\n\
             # <vector> <class> <the adapter's reason> [-- note]\n\
             # A reason is a source check's or a pull's code for the binding, or `call` for a\n\
             # refusal at call time, which carries no code; its note says why. `needs client\n\
             # change:` names the change to the HTTP client a vector waits on.\n\
             # Written by tests/conformance.rs under CONFORMANCE_BLESS=1.\n",
        );
        for line in &lines {
            text.push_str(&line.render());
            text.push('\n');
        }
        std::fs::write(corpus.coverage_path, text).unwrap();
        return;
    }
    assert!(
        problems.is_empty(),
        "{} differences from the {} coverage file:\n{}",
        problems.len(),
        corpus.name,
        problems.join("\n")
    );
    assert_eq!(failed, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn the_openapi_31_conformance_corpus() {
    run(&CORPUS_31).await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_openapi_30_delta_corpus() {
    run(&CORPUS_30).await;
}

#[test]
fn request_equality_ignores_escape_case_and_header_order() {
    assert_eq!(
        target_key("https://a.test/%c3%a9?q=%7e"),
        "https://a.test/%C3%A9?q=%7E"
    );
    let sent = |headers: &[(&str, &str)]| -> Vec<(String, Vec<u8>)> {
        headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.as_bytes().to_vec()))
            .collect()
    };
    assert_eq!(
        compared_headers(&sent(&[("B", "2"), ("a", "1"), ("Host", "x")]), false),
        compared_headers(&sent(&[("A", "1"), ("b", "2")]), false)
    );
    let body = b"--X\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--X--\r\n";
    let other = b"--Y\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--Y--\r\n";
    assert_eq!(parts(body, "X"), parts(other, "Y"));
    assert!(parts(body, "X").is_some_and(|p| p.len() == 1));
    let _ = JsonKind::Null;
}
