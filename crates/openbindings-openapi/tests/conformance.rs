//! The OpenAPI kinds' conformance corpora, run against this adapter: the OpenAPI 3.1 kind's
//! corpus and the OpenAPI 2.0, 3.0 and 3.2 kinds' delta corpora.
//!
//! Each corpus is copied into its folder under `tests/fixtures/`
//! (`conformance/` for 3.1, `conformance-20/` for 2.0, `conformance-30/` for 3.0,
//! `conformance-32/` for 3.2), whose `PROVENANCE.md` names the specification commit it comes
//! from. Every request and response vector is invoked through the SDK's checked binding invoker, with a scripted transport that
//! records each request the adapter sends and plays the vector's responses in order. Each
//! candidate identifier a vector's OBI names as a source kind selects this adapter's private
//! kind for the same OpenAPI line: `openbindings.openapi-3.2@1` the 3.2 kind,
//! `openbindings.openapi-3.1@1` the 3.1 kind, `openbindings.openapi-3.0@1` the 3.0 kind and
//! `openbindings.openapi-2.0@1` the 2.0 kind.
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
//! A vector that ends in a challenge passes only when the challenge describes what its
//! `requires` says a context that proceeds holds, each variable and credential in the
//! required lists of the branch that offers it, and when a strict answer, holding exactly
//! what the challenge's schema requires, proceeds: it is never refused, and the request it
//! sends goes to the destination the answer names, with the credentials it supplies.
//!
//! Every vector that does not pass is listed with its reason in its corpus's
//! `COVERAGE.txt`, so a change in coverage shows in review. The test fails on any failed
//! vector that file does not account for, and on any difference from it. A line whose reason
//! begins `needs client change:` records a vector that needs a change to the HTTP client this
//! adapter builds on; it counts as profile whether the vector is refused or still differs.
//! A `known` line pins the exact observed difference of an adapter gap outside the current
//! changes. A different outcome or a fix for that vector requires updating the record.
//! Run with `CONFORMANCE_BLESS=1` to rewrite the files; notes after ` -- ` on an unchanged
//! line are kept.
//!
//! The 3.2 corpus holds exactly the vectors its `format.json` counts, each counted once. Its
//! response vectors are never recorded: each must pass, with its request count, outcome and
//! values compared on their own, so a failure after a retained prefix of values (OA32-034)
//! shows every difference. Its coverage file records request vectors alone, and
//! `CONFORMANCE_BLESS` rewrites nothing while a response vector differs.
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
use openbindings_openapi::{
    DirectLoopback, KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, OpenApiDiagnostic, Options,
    RefusalClass, ResourceInput, ResourceLayout,
};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write as _,
    io::Read as _,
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
    /// How the READMEs name this corpus where they state its totals.
    label: &'static str,
    /// The corpus's `format.json`, where its files must hold exactly the vectors it counts,
    /// each once, and every response vector must pass: such a corpus's coverage file records
    /// request vectors alone, and blessing never records a response vector.
    format: Option<&'static str>,
}

/// The READMEs that state each corpus's totals, which the corpus test keeps current.
const READMES: [&str; 2] = [
    concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md"),
];

/// What the READMEs say of a corpus's totals: one line holding `<label> <total> vectors give
/// <passed> passes and <profile> refusals`. Each README must say it as the run found it; under
/// `CONFORMANCE_BLESS` the run writes it there instead.
fn check_totals(
    label: &str,
    passed: usize,
    profile: usize,
    known: usize,
    failed: usize,
) -> Vec<String> {
    let total = passed + profile + known + failed;
    let s = if profile == 1 { "" } else { "s" };
    let mut stated =
        format!("{label} {total} vectors give {passed} passes and {profile} refusal{s}");
    if known == 1 {
        stated.push_str(", with 1 known difference");
    } else if known > 1 {
        let _ = write!(stated, ", with {known} known differences");
    }
    if failed > 0 {
        let _ = write!(stated, ", with {failed} failures");
    }
    let bless = std::env::var_os("CONFORMANCE_BLESS").is_some();
    let mut problems = Vec::new();
    for path in READMES {
        let text = std::fs::read_to_string(path).unwrap();
        let mut found = false;
        let mut rewritten = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            match line.find(label) {
                Some(at) => {
                    found = true;
                    let end = [
                        " failures",
                        " known differences",
                        " known difference",
                        " refusals",
                        " refusal",
                    ]
                    .into_iter()
                    .find_map(|last| line[at..].find(last).map(|end| at + end + last.len()))
                    .unwrap_or(line.len());
                    if line[at..end] != stated {
                        problems.push(format!(
                            "{path} says `{}` where the run found `{stated}`",
                            &line[at..end]
                        ));
                    }
                    rewritten.push_str(&line[..at]);
                    rewritten.push_str(&stated);
                    rewritten.push_str(&line[end..]);
                }
                None => rewritten.push_str(line),
            }
        }
        if !found {
            problems.push(format!("{path} does not state `{stated}`"));
        }
        if bless && rewritten != text {
            std::fs::write(path, rewritten).unwrap();
        }
    }
    if bless { Vec::new() } else { problems }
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
    label: "the 3.1 corpus's",
    format: None,
};
/// The OpenAPI 2.0 kind's delta corpus.
const CORPUS_20: Corpus = Corpus {
    name: "OpenAPI 2.0",
    requests: include_str!("fixtures/conformance-20/requests.json"),
    responses: include_str!("fixtures/conformance-20/responses.json"),
    coverage: include_str!("fixtures/conformance-20/COVERAGE.txt"),
    coverage_path: concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/conformance-20/COVERAGE.txt"
    ),
    label: "the 2.0 delta corpus's",
    format: None,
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
    label: "the 3.0 delta corpus's",
    format: None,
};
/// The OpenAPI 3.2 kind's delta corpus.
const CORPUS_32: Corpus = Corpus {
    name: "OpenAPI 3.2",
    requests: include_str!("fixtures/conformance-32/requests.json"),
    responses: include_str!("fixtures/conformance-32/responses.json"),
    coverage: include_str!("fixtures/conformance-32/COVERAGE.txt"),
    coverage_path: concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/conformance-32/COVERAGE.txt"
    ),
    label: "the 3.2 delta corpus's",
    format: Some(include_str!("fixtures/conformance-32/format.json")),
};
/// Each candidate identifier, as a JSON string, with this adapter's kind for the same
/// OpenAPI line.
const CANDIDATES: [(&str, &str); 4] = [
    ("\"openbindings.openapi-3.2@1\"", KIND_32),
    ("\"openbindings.openapi-3.1@1\"", KIND_31),
    ("\"openbindings.openapi-3.0@1\"", KIND_30),
    ("\"openbindings.openapi-2.0@1\"", KIND_20),
];
/// The vector's OBI with each candidate identifier replaced by this adapter's kind for its
/// OpenAPI line, or why it cannot be: a candidate identifier anywhere but a source's kind.
fn translated(vector: JsonRef<'_>) -> Result<String, String> {
    let obi = vector.get("obi").unwrap();
    let sources = obi
        .get("sources")
        .and_then(|s| s.members())
        .map_or(0, Iterator::count);
    let mut text = obi.text().into_owned();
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
    requires_content_length: bool,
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
                        let headers = wire
                            .headers()
                            .iter()
                            .map(|h| (h.name().to_ascii_lowercase(), h.value().to_vec()))
                            .collect();
                        recorder.sent.borrow_mut().push(Sent {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
                            headers,
                            requires_content_length: wire.requires_content_length(),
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
fn string<'a>(value: JsonRef<'a>, name: &str) -> Option<Cow<'a, str>> {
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
            (name.into_owned(), octets(&value))
        })
        .collect()
}
fn reply(value: JsonRef<'_>) -> Reply {
    Reply {
        status: value.get("status").unwrap().text().parse().unwrap(),
        headers: headers(value),
        body: hex(string(value, "bodyHex").as_deref().unwrap_or("")),
        complete: boolean(value, "complete", true),
        observable: boolean(value, "observable", true),
        abandon: string(value, "end").as_deref() == Some("abandon"),
    }
}

/// The redirect statuses a host follows (RFC 9110 section 15.4).
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];

/// Where a host following the `Location` of each scripted redirect from `start` ends: the
/// URI it finally read and that response's octets. `None` when the host withholds or lacks
/// the final octets: a hop its destination policy denies, an opaque redirect, a `Location`
/// that is missing or names no scripted resource, more than `limit` hops, or a last
/// response that is not a complete `200`. Each `Location` resolves against the URI that
/// gave it.
fn followed(
    scripted: &BTreeMap<Cow<'_, str>, Reply>,
    start: &str,
    denied: &[Cow<'_, str>],
    limit: usize,
) -> Option<(String, Vec<u8>)> {
    let mut at = start.to_owned();
    for _ in 0..=limit {
        if denied.iter().any(|denied| *denied == at) {
            return None;
        }
        let reply = scripted.get(at.as_str())?;
        if !reply.observable {
            return None;
        }
        if !REDIRECTS.contains(&reply.status) {
            return (reply.status == 200 && reply.complete).then(|| (at, reply.body.clone()));
        }
        let (_, location) = reply
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))?;
        let mut next = url::Url::parse(&at)
            .ok()?
            .join(std::str::from_utf8(location).ok()?)
            .ok()?;
        next.set_fragment(None);
        at = next.into();
    }
    None
}

/// The provider's options for a vector: the host's redirect ceiling and description size
/// ceiling, and each resource the vector supplies with a complete `200` as a copy the host
/// holds for its URI, which counts as a reading of it. A resource other than the entry that
/// the vector scripts as a redirect is the copy the host holds after following it: the URI
/// finally read is supplied once, with every URI requested that led there as its aliases. A
/// redirect that ends at the entry location adds no alias, and the entry keeps its bytes.
/// This implementation never retrieves.
fn options(vector: JsonRef<'_>) -> Options {
    options_with(vector, &[])
}

/// The provider's options for a vector, with the layout a host that knows a resource's
/// layout supplies with the copy it holds at that URI. The corpus supplies none.
fn options_with(vector: JsonRef<'_>, layouts: &[(&str, ResourceLayout)]) -> Options {
    let layout = |uri: &str| {
        let known = layouts.iter().find(|(at, _)| *at == uri);
        known.map(|(_, layout)| layout.clone()).unwrap_or_default()
    };
    let mut options = Options::default();
    if let Some(fixtures) = vector.get("host") {
        if let Some(limit) = fixtures.get("redirectLimit") {
            options.limits.redirects = limit.text().parse().unwrap();
        }
        if let Some(limit) = fixtures.get("maxDescriptionBytes") {
            options.source_bytes = limit.text().parse().unwrap();
        }
        if let Some(limit) = fixtures.get("maxResponseBytes") {
            options.limits.body_bytes = limit.text().parse().unwrap();
        }
    }
    let proxied: BTreeSet<_> = vector
        .get("host")
        .and_then(|host| host.get("proxiedOrigins"))
        .and_then(|origins| origins.elements())
        .into_iter()
        .flatten()
        .filter_map(|origin| origin.as_str())
        .collect();
    // The scripted host connects directly unless a vector says otherwise (OA31-102).
    let direct_origins = vector
        .get("context")
        .and_then(|context| context.get("credentials"))
        .and_then(|credentials| credentials.members())
        .into_iter()
        .flatten()
        .filter_map(|member| member.name.as_str())
        .filter(|origin| !proxied.contains(origin))
        .map(Cow::into_owned)
        .collect();
    options.direct_loopback = DirectLoopback::Origins(direct_origins);
    let denied: Vec<Cow<'_, str>> = vector
        .get("host")
        .and_then(|h| h.get("deniedResolvedUrls"))
        .and_then(|d| d.elements())
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str())
        .collect();
    let entry_location = vector
        .get("obi")
        .and_then(|obi| obi.at("/sources/api/data"))
        .filter(|data| data.get("document").is_none())
        .and_then(|data| string(data, "location"));
    let entry_location = entry_location.as_deref();
    let scripted: BTreeMap<Cow<'_, str>, Reply> = vector
        .get("resources")
        .and_then(|r| r.members())
        .into_iter()
        .flatten()
        .map(|resource| (resource.name.as_str().unwrap(), reply(resource.value)))
        .collect();
    // Each URI finally read through redirects, with its bytes and every URI requested that
    // led there. One that ends at the entry location gives no alias: those bytes are the
    // entry's, and a resource at the entry's identity would collide with it.
    let mut finals: BTreeMap<String, (Vec<u8>, Vec<String>)> = BTreeMap::new();
    let limit = options.limits.redirects.min(20);
    for (uri, reply) in &scripted {
        let uri: &str = uri;
        if entry_location == Some(uri) || !REDIRECTS.contains(&reply.status) {
            continue;
        }
        if let Some((last, body)) = followed(&scripted, uri, &denied, limit)
            && entry_location != Some(last.as_str())
        {
            let (_, aliases) = finals.entry(last).or_insert_with(|| (body, vec![]));
            aliases.push(uri.to_owned());
        }
    }
    for (last, (body, aliases)) in &finals {
        options.resources.push(
            ResourceInput::at(last, body.clone())
                .and_then(|input| input.aliases(aliases.clone()))
                .map(|input| input.layout(layout(last)))
                .expect("a redirected resource identity"),
        );
    }
    for resource in vector
        .get("resources")
        .and_then(|r| r.members())
        .into_iter()
        .flatten()
    {
        let uri = resource.name.as_str().unwrap();
        let reply = reply(resource.value);
        if reply.status == 200
            && reply.complete
            && !denied.contains(&uri)
            && !finals.contains_key(&*uri)
        {
            if entry_location == Some(&*uri) {
                options
                    .location_documents
                    .insert(uri.into_owned(), reply.body.into());
            } else {
                options.resources.push(
                    ResourceInput::at(&uri, reply.body)
                        .map(|input| input.layout(layout(&uri)))
                        .expect("a resource identity"),
                );
            }
        }
    }
    options
}

/// What one invocation did.
struct Run {
    sent: Vec<Sent>,
    values: Vec<JsonValue>,
    terminal: Result<(), InvocationError>,
    refusal_class: Option<RefusalClass>,
    call_refusal: Option<String>,
    profile_refusal: Option<&'static str>,
}

async fn invoke(vector: JsonRef<'_>) -> Result<Run, String> {
    invoke_with(vector, None, &options).await
}

/// Why no adapter is made for the vector's host. No call can then start, so nothing is sent. The
/// first wording appears only where the vector expects no request and this class of refusal. That
/// is all it says: a `known` line of `COVERAGE.txt` can pin the other wording too, and document
/// reads the vector expects are not compared.
fn host_refused(vector: JsonRef<'_>, error: &openbindings_openapi::Error) -> String {
    let expected = vector.get("expected");
    let silent = expected
        .and_then(|e| e.get("operationRequests"))
        .and_then(|r| r.elements())
        .is_some_and(|mut requests| requests.next().is_none());
    let class = expected
        .and_then(|e| e.get("terminal"))
        .and_then(|t| string(t, "refusal"));
    if silent && class.is_some() && class.as_deref() == error.class().map(|c| c.as_str()) {
        format!("the adapter is not made for this host: {}", error.code())
    } else {
        format!("options refused: {}", error.code())
    }
}

/// How long a row whose input breaks off is watched for a request. The same row with its close
/// event sends within milliseconds.
const BROKEN_OFF: std::time::Duration = std::time::Duration::from_millis(500);

/// Invoke the vector, with `answer` in place of its context when one is given, under the
/// provider's options `host` gives for it.
async fn invoke_with(
    vector: JsonRef<'_>,
    answer: Option<&JsonValue>,
    host: &impl Fn(JsonRef<'_>) -> Options,
) -> Result<Run, String> {
    let obi = translated(vector)?;
    let document = openbindings::Document::parse(&obi)
        .map_err(|_| "the OBI does not parse".to_owned())?
        .validate()
        .map_err(|_| "the OBI does not validate".to_owned())?
        .conformant()
        .ok_or_else(|| "the OBI is not conformant".to_owned())?;
    let context = match answer {
        Some(answer) => answer.clone(),
        None => vector.get("context").unwrap().to_owned(),
    };
    let context = Context::try_from(context).map_err(|_| "the context is not admitted")?;
    let request = BindingRequest::new(document, BINDING).with_context(context);

    let fixtures = vector.get("host");
    let options = host(vector);
    let mut host = Host::default();
    if let Some(fixtures) = fixtures {
        host.may_resend = boolean(fixtures, "mayResendUnreported", false);
        host.denied = fixtures
            .get("deniedResolvedUrls")
            .and_then(|d| d.elements())
            .into_iter()
            .flatten()
            .map(|u| u.as_str().unwrap().into_owned())
            .collect();
        // A host removes the codings it has decoders for; a coding outside its list cannot
        // be removed, so the host delivers the octets as received.
        if let Some(decoders) = fixtures.get("contentDecoders") {
            let decoders: Vec<String> = decoders
                .elements()
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_str().map(|d| d.to_ascii_lowercase()))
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
            // An HTTP client keeps interim responses to itself (RFC 9110 §15.2).
            .filter(|reply| !(100..200).contains(&reply.status) || reply.status == 101)
            .collect(),
    );
    let host = Rc::new(host);
    let provider = OpenApi::new(options)
        .map_err(|e| host_refused(vector, &e))?
        .with_transport(transport(host.clone()));
    let inputs: Vec<JsonValue> = vector
        .get("inputEvents")
        .and_then(|e| e.elements())
        .into_iter()
        .flatten()
        .filter_map(|event| string(event, "valueJson"))
        .map(|text| JsonValue::parse(&*text).unwrap())
        .collect();
    let call = provider
        .invoke(request, CancellationToken::new())
        .map_err(|_| "the request is not admitted".to_owned())?;
    let control = call.control();
    let closes = vector
        .get("inputEvents")
        .and_then(|e| e.elements())
        .into_iter()
        .flatten()
        .any(|event| event.get("close").is_some());
    let (mut input, mut output) = call.split();
    let sending = async {
        for value in inputs {
            if input.send(value).await.is_err() {
                break;
            }
        }
        // A row whose input never closes leaves it open. The call holds it until the row ends,
        // because dropping it would cancel the call.
        if closes {
            host.closed.set(true);
            input.close();
        }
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
    let running = async { tokio::join!(sending, receiving).1 };
    let (values, terminal) = if closes {
        running.await
    } else {
        tokio::time::timeout(BROKEN_OFF, running)
            .await
            .unwrap_or_else(|_| (vec![], Err(InvocationError::transport_closed())))
    };
    if let Some(diagnostic) = control.diagnostic()
        && let Some(why) = diagnostic.downcast_ref::<OpenApiDiagnostic>()
    {
        sdk::check_reason(why);
    }
    let mut refusal_class = None;
    let mut profile_refusal = None;
    let mut call_refusal = None;
    if terminal.as_ref().is_err_and(|e| e.code() == "ERR_REFUSED") {
        let diagnostic = control.diagnostic().ok_or("missing refusal diagnostic")?;
        let why = diagnostic
            .downcast_ref::<OpenApiDiagnostic>()
            .ok_or("wrong diagnostic type")?;
        let refusal = why.refusal().ok_or("missing refusal reason")?;
        // These vectors distinguish the declaration or election at fault as well as its class.
        if let Some(expected) = match string(vector, "id").as_deref() {
            Some("Q32-010") => Some(
                r##"target-absent: The Path Item reference for "/items" names "parts.json#/components/pathItems/items", which does not resolve to a supplied Path Item. Correct the description at "/paths/~1items/$ref"."##,
            ),
            Some("Q32-016") => Some(
                r#"target-absent: The Path Item at "/items" declares no additional method named "manage". It declares "Manage" (OA32-013). Correct binding data at "/additionalMethod"."#,
            ),
            Some("Q32-017") => Some(
                r##"additional-method-reserved: The method "GET" belongs to the Path Item field "get", not to additionalOperations (OA32-013). Correct binding data at "/additionalMethod"."##,
            ),
            Some("Q32-018") => Some(
                r##"additional-method-excluded: The kind excludes the CONNECT method (OA32-013). Correct binding data at "/additionalMethod"."##,
            ),
            Some("Q32-019") => Some(
                r##"ambiguous-path-item-merge: Referenced Path Items both declare the additional method "REPORT" at "/paths/~1items/additionalOperations/REPORT" and "/components/pathItems/extra/additionalOperations/REPORT" (OA32-013). Correct the description at "/components/pathItems/extra/additionalOperations/REPORT"."##,
            ),
            Some("Q32-088") => Some(
                r##"body-unsendable: The body member at "/body/a" cannot be sent as application/x-www-form-urlencoded. The schema identifier "https://docs.example/type" referenced at "/paths/~1items/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/a/$ref" is declared at both "/components/schemas/One" and "/components/schemas/Two" (OA32-010). Correct the description at "/paths/~1items/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/a/$ref"."##,
            ),
            _ => None,
        } {
            assert_eq!(refusal.to_string(), expected);
        }
        call_refusal = Some(refusal.code().to_string());
        // Each refusal in the pinned corpus has a determined cause.
        let class = why
            .class()
            .ok_or_else(|| format!("missing OA31-135 class for {}", refusal.code()))?;
        refusal_class = Some(class);
        if let Some(expected) = vector
            .get("expected")
            .and_then(|e| e.get("terminal"))
            .and_then(|t| t.get("refusal"))
            .and_then(|c| c.as_str())
            && class.as_str() != expected
        {
            if class == RefusalClass::NotSupported {
                profile_refusal = Some(refusal.code());
            } else {
                return Err(format!(
                    "OA31-135 refusal class {} differs from {expected} ({})",
                    class.as_str(),
                    refusal.code()
                ));
            }
        }
    }
    let sent = host.sent.borrow().clone();
    Ok(Run {
        sent,
        values,
        terminal,
        refusal_class,
        call_refusal,
        profile_refusal,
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
/// Whether request equality compares content of this media type by JSON value: the kinds'
/// JSON media, `text/json` among them (OA31-073).
fn json_media(essence: &str) -> bool {
    matches!(essence, "application/json" | "text/json") || essence.ends_with("+json")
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
                && media(&v).is_some_and(|(essence, _)| essence.starts_with("multipart/"))
            {
                (n, without_boundary(&v))
            } else {
                (n, v)
            }
        })
        .collect();
    if out.iter().filter(|(name, _)| name == "accept").count() == 1 {
        out.retain(|(name, value)| name != "accept" || value != b"*/*");
    }
    out.sort();
    out
}

/// A multipart media type without its `boundary` parameter.
fn without_boundary(value: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(value);
    let mut kept = text.split(';').map(str::trim).filter(|parameter| {
        let name = parameter.split('=').next().unwrap_or_default();
        !name.trim().eq_ignore_ascii_case("boundary")
    });
    let essence = kept.next().unwrap_or_default().to_ascii_lowercase();
    let mut out = vec![essence];
    out.extend(kept.map(str::to_owned));
    out.join("; ").into_bytes()
}

/// One header field line: its lowercase name and its value.
type Field = (String, Vec<u8>);
/// One multipart part: its header lines and its content.
type Part = (Vec<Field>, Content);
#[derive(Debug, PartialEq)]
enum Content {
    Octets(Vec<u8>),
    Parts(Vec<Part>),
}
/// The parts of multipart content: each part's header lines and content. Content that is multipart
/// itself is its parts, and its `Content-Type` stands without the boundary, since a boundary counts
/// at no level (the 3.2 corpus's README).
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
        let mut headers: Vec<Field> = part[..split]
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
        let body = &part[split + 4..];
        let kind = headers.iter_mut().find(|(name, _)| name == "content-type");
        let nested = kind.and_then(|(_, value)| match media(value)? {
            (essence, Some(boundary)) if essence.starts_with("multipart/") => {
                let inner = parts(body, &boundary)?;
                *value = without_boundary(value);
                Some(inner)
            }
            _ => None,
        });
        let content = nested.map_or_else(|| Content::Octets(body.to_vec()), Content::Parts);
        out.push((headers, content));
        at = next + delimiter.len();
    }
}

/// `body` without the `gzip` coding the kind applied, which request equality leaves out
/// (OA31-116). `None` for anything else, octets the binding supplies included.
fn decoded(headers: &[(String, Vec<u8>)], body: &[u8]) -> Option<Vec<u8>> {
    let field = |name: &str| {
        let found = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
        found.map(|(_, v)| v.as_slice())
    };
    let (essence, _) = media(field("content-type")?)?;
    let written = essence.starts_with("text/")
        || json_media(&essence)
        || essence == "application/x-www-form-urlencoded"
        || essence == "multipart/form-data";
    let mut out = vec![];
    (written && field("content-encoding")?.eq_ignore_ascii_case(b"gzip"))
        .then(|| flate2::read::MultiGzDecoder::new(body).read_to_end(&mut out))?
        .ok()?;
    Some(out)
}

/// Why `sent` is not the request `expected` describes under request equality, or `None`.
fn differs(sent: &Sent, expected: JsonRef<'_>) -> Option<String> {
    let method = string(expected, "method").unwrap();
    if sent.method != method {
        return Some(format!("method {} where {method} is expected", sent.method));
    }
    let target = string(expected, "targetUri").unwrap();
    if target_key(&sent.target) != target_key(&target) {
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
    let body = hex(string(expected, "bodyHex").as_deref().unwrap_or(""));
    let (content, body) = match (decoded(&sent.headers, &sent.body), decoded(&wanted, &body)) {
        (Some(content), Some(body)) => (content, body),
        _ => (sent.body.clone(), body),
    };
    let content_type = wanted
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
        .and_then(|(_, v)| media(v));
    let same = match &content_type {
        Some((essence, _)) if json_media(essence) => {
            match (JsonValue::parse(&content[..]), JsonValue::parse(&body[..])) {
                (Ok(a), Ok(b)) => a.semantic_eq(&b) == Some(true),
                _ => content == body,
            }
        }
        Some((essence, Some(boundary))) if essence.starts_with("multipart/") => {
            let actual = sent
                .headers
                .iter()
                .find(|(n, _)| n == "content-type")
                .and_then(|(_, v)| media(v))
                .and_then(|(_, b)| b);
            match actual {
                Some(actual) => {
                    parts(&content, &actual).is_some()
                        && parts(&content, &actual) == parts(&body, boundary)
                }
                None => false,
            }
        }
        _ => content == body,
    };
    (!same).then(|| {
        format!(
            "content {:?} where {:?} is expected",
            String::from_utf8_lossy(&content),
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
    match string(expected, "outcome").as_deref().unwrap() {
        "success" => None,
        "refused" => Some("ERR_REFUSED".into()),
        "contextRequired" => Some("CONTEXT_REQUIRED".into()),
        "exchangeFailure" => Some("ERR_EXECUTION_FAILED".into()),
        "cancelled" => Some("ERR_CANCELLED".into()),
        _ => Some(string(expected, "code").unwrap().into_owned()),
    }
}

/// The credential names the vector's context holds under `origin`.
fn held(vector: JsonRef<'_>, origin: &str) -> BTreeSet<String> {
    let credentials = vector.get("context").and_then(|c| c.get("credentials"));
    (credentials.and_then(|c| c.get(origin)?.members()))
        .into_iter()
        .flatten()
        .filter_map(|m| m.name.as_str().map(Cow::into_owned))
        .collect()
}
/// Whether the vector's input fills the parameter that shares the field of `scheme`: an API
/// key's (OA31-098), or `Authorization` for a Swagger 2.0 `basic` or `oauth2` login (OA20-038).
/// An undefined value fills nothing, unless Swagger 2.0 or the parameter's `content` makes it one
/// (OA31-061).
fn supplied(vector: JsonRef<'_>, scheme: &str) -> bool {
    let place = || {
        let document = vector.at("/obi/sources/api/data/document")?;
        if let Some(schemes) = document.get("securityDefinitions") {
            let login = schemes.get(scheme)?;
            if string(login, "type")? != "apiKey" {
                return Some(("header".into(), "Authorization".into(), true));
            }
            return Some((string(login, "in")?, string(login, "name")?, true));
        }
        let key = document.at("/components/securitySchemes")?.get(scheme)?;
        let (location, name) = (string(key, "in")?, string(key, "name")?);
        let written = has_content(vector, document, &location, &name);
        Some((location, name, written))
    };
    let Some((location, name, any_value)) = place() else {
        return false;
    };
    let events = vector.get("inputEvents").and_then(|e| e.elements());
    (events.into_iter().flatten())
        .filter_map(|event| JsonValue::parse(&*string(event, "valueJson")?).ok())
        .any(|input| {
            let fields = input.view().get(&location).and_then(|part| part.members());
            fields.into_iter().flatten().any(|field| {
                (any_value || !undefined(field.value))
                    && (field.name.as_str())
                        .is_some_and(|field| same_field(&location, &field, &name))
            })
        })
}
fn same_field(location: &str, one: &str, other: &str) -> bool {
    one == other || location == "header" && one.eq_ignore_ascii_case(other)
}
/// Whether a style leaves the value out: `null`, or an array or object that holds nothing else.
fn undefined(value: JsonRef<'_>) -> bool {
    let null = |value: JsonRef<'_>| value.text() == "null";
    null(value)
        || value.elements().is_some_and(|mut items| items.all(null))
        || (value.members()).is_some_and(|mut members| members.all(|m| null(m.value)))
}
/// Whether the parameter of the target at `location` and `name` declares `content`.
fn has_content(vector: JsonRef<'_>, document: JsonRef<'_>, location: &str, name: &str) -> bool {
    let declared = || {
        let target = vector.at("/obi/bindings/call.api/data")?;
        let item = document.get("paths")?.get(&string(target, "path")?)?;
        let operation = string(target, "method").and_then(|method| item.get(&method));
        [operation, Some(item)]
            .into_iter()
            .flatten()
            .filter_map(|at| at.get("parameters")?.elements())
            .flatten()
            .map(|parameter| {
                let to = string(parameter, "$ref");
                to.and_then(|to| document.at(to.strip_prefix('#')?))
                    .unwrap_or(parameter)
            })
            .find(|parameter| {
                string(*parameter, "in").is_some_and(|at| at == location)
                    && string(*parameter, "name").is_some_and(|n| same_field(location, &n, name))
            })
    };
    declared().is_some_and(|parameter| parameter.get("content").is_some())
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
            .map(|n| n.as_str().unwrap().into_owned())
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
            // Each variable is required by the declared-server branch that offers the URLs:
            // named in its `variables` schema's `required` list, or fixed by its `const`.
            let declared = sdk::server_branches(&challenge)
                .into_iter()
                .find(|branch| branch["properties"].get("url").is_some());
            let Some(declared) = declared else {
                return Some("the challenge offers no declared server".into());
            };
            let schema = &declared["properties"]["variables"];
            let branch_required = |name: &str| {
                declared["required"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|n| n == "variables"))
                    && (schema["required"]
                        .as_array()
                        .is_some_and(|r| r.iter().any(|n| n == name))
                        || schema["const"].get(name).is_some())
            };
            for name in names(variables) {
                if !branch_required(&name) {
                    return Some(format!("the challenge does not require variable {name}"));
                }
            }
        }
    }
    if let Some(origin) = string(requires, "credentialOrigin") {
        // Every alternative that needs credentials asks for them under the destination origin,
        // and the anonymous one asks for none.
        for alternative in &alternatives {
            match (
                sdk::selected(alternative).is_empty(),
                sdk::credential_origin(alternative),
            ) {
                (false, Some(have)) if have != origin => {
                    return Some(format!("credentials for {have} where {origin} is expected"));
                }
                (false, None) => {
                    return Some(format!(
                        "an alternative asks for no credentials where {origin} is expected"
                    ));
                }
                (true, Some(have)) if have != origin => {
                    return Some(format!(
                        "required parameter credentials for {have} where {origin} is expected"
                    ));
                }
                _ => {}
            }
            let required = alternative["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|n| n == "credentials"));
            if !sdk::selected(alternative).is_empty() && !required {
                return Some("an alternative does not require its credentials".into());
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
    // Without `securityChoices` the login is the one the context elects, and no other is offered.
    if requires.get("securityChoices").is_none()
        && let Some(elected) = (vector.get("context")).and_then(|context| context.get("security"))
    {
        let mut want = names(elected);
        want.sort();
        for alternative in &alternatives {
            let mut have = sdk::selected(alternative);
            have.sort();
            if have != want {
                return Some(format!(
                    "security {have:?} where the context elects {want:?}"
                ));
            }
        }
    }
    if let Some(groups) = requires.get("credentialGroups") {
        let wanted: BTreeSet<BTreeSet<_>> = groups
            .elements()?
            .map(|g| names(g).into_iter().collect())
            .collect();
        let mut actual = BTreeSet::new();
        for branch in &alternatives {
            if let Some(origin) = sdk::credential_origin(branch) {
                let schema = &branch["properties"]["credentials"]["properties"][origin.as_str()];
                for group in schema["allOf"].as_array().into_iter().flatten() {
                    let aliases = group["anyOf"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|choice| choice["required"][0].as_str().map(str::to_owned))
                        .collect();
                    actual.insert(aliases);
                }
            }
        }
        if actual != wanted {
            return Some(format!(
                "credential groups {actual:?} where {wanted:?} are expected"
            ));
        }
    }
    // Each choice by itself: it asks for one credential of every group of its own that the
    // context does not hold and the input does not supply, and for none that the input does
    // supply (OA31-130). What all choices ask for, below, would not show that one of them forgot
    // its own.
    for alternative in &alternatives {
        let asked: BTreeSet<String> = sdk::credentials(alternative).into_iter().collect();
        if let Some(scheme) = asked.iter().find(|scheme| supplied(vector, scheme)) {
            return Some(format!(
                "a choice of {:?} asks for {scheme:?}, whose field the input supplies",
                sdk::selected(alternative)
            ));
        }
        for scheme in sdk::selected(alternative) {
            let group = (requires.get("credentialGroups").and_then(|g| g.elements()))
                .into_iter()
                .flatten()
                .map(names)
                .find(|group| group.contains(&scheme))
                .unwrap_or_else(|| vec![scheme.clone()]);
            let origin = string(requires, "credentialOrigin")
                .map(Cow::into_owned)
                .or_else(|| sdk::credential_origin(alternative));
            if !group.iter().any(|name| {
                asked.contains(name)
                    || origin
                        .as_deref()
                        .is_some_and(|at| held(vector, at).contains(name))
                    || supplied(vector, name)
            }) {
                return Some(format!(
                    "a choice of {:?} does not ask for {scheme:?}",
                    sdk::selected(alternative)
                ));
            }
        }
    }
    if let Some(schemes) = requires.get("credentialSchemes") {
        // The entries every context that proceeds holds, whichever alternative it elects.
        // Beyond them an alternative asks only for the credentials of its own schemes. A
        // challenge describes the whole context of the next attempt, so it can also ask for
        // what the supplied context already holds there, which the vector need not list.
        let held = (string(requires, "credentialOrigin").as_deref())
            .map(|origin| held(vector, origin))
            .unwrap_or_default();
        let want: BTreeSet<String> = names(schemes).into_iter().collect();
        let asked: Vec<BTreeSet<String>> = alternatives
            .iter()
            .map(|a| sdk::credentials(a).into_iter().collect())
            .collect();
        let have = asked
            .iter()
            .cloned()
            .reduce(|all, one| &all & &one)
            .unwrap_or_default();
        if !want.is_subset(&have) || !(&have - &want).is_subset(&held) {
            return Some(format!("credentials {have:?} where {want:?} are expected"));
        }
        for (alternative, asked) in alternatives.iter().zip(&asked) {
            let own: BTreeSet<String> = sdk::selected(alternative).into_iter().collect();
            let extra = &(asked - &want) - &own;
            if !extra.is_empty() {
                return Some(format!(
                    "an alternative asks for {extra:?}, credentials it does not name"
                ));
            }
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
                    && text.contains(&*secret)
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
    outcome_differs(run, expected, vector).or_else(|| values_differ(run, expected))
}

/// Why the run's terminal outcome is not the one `expected` states, a challenge's
/// requirements included, or `None`.
fn outcome_differs(run: &Run, expected: JsonRef<'_>, vector: JsonRef<'_>) -> Option<String> {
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
    None
}

/// Why the values the run produced, whatever its outcome, are not those `expected` lists in
/// order, or `None`.
fn values_differ(run: &Run, expected: JsonRef<'_>) -> Option<String> {
    let values: Vec<JsonValue> = expected
        .get("valuesJson")
        .and_then(|v| v.elements())
        .into_iter()
        .flatten()
        .map(|v| JsonValue::parse(&*v.as_str().unwrap()).unwrap())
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

/// A secret no vector holds, for the credentials of a strict answer.
const SECRET: &str = "conformance-secret";

/// The context a strict caller answers `challenge` with, holding exactly what its schema
/// requires, and the origin that answer names as the destination when it names one. For a
/// server: the first declared URL with its variables as the schema has them (each `const`
/// kept, each other required variable given a fixed value), or a base URL of its own when
/// that is the only choice. For credentials: the first alternative that needs them, each a
/// fixed secret (a user name and password for HTTP Basic), with any server the schema fixes.
fn strict_answer(challenge: &serde_json_compat::Value) -> Option<(JsonValue, Option<String>)> {
    use serde_json_compat::{Map, Value, json};
    let schema = &challenge["schema"];
    let origin_of = |url: &str| {
        url::Url::parse(url)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization())
    };
    if schema["properties"]
        .get("server")
        .is_some_and(|s| s.get("const").is_none())
    {
        let branches = sdk::server_branches(challenge);
        if let Some(declared) = branches
            .iter()
            .find(|branch| branch["properties"].get("url").is_some())
        {
            let url = declared["properties"]["url"]["enum"][0]
                .as_str()?
                .to_owned();
            let declared_variables = &declared["properties"]["variables"];
            let mut variables = Map::new();
            if let Some(kept) = declared_variables.get("const") {
                variables = kept.as_object()?.clone();
            } else {
                for name in declared_variables["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let name = name.as_str()?;
                    let value = declared_variables["properties"][name]
                        .get("const")
                        .cloned()
                        .unwrap_or_else(|| json!("conformance"));
                    variables.insert(name.to_owned(), value);
                }
            }
            let mut expanded = url.clone();
            for (name, value) in &variables {
                expanded = expanded.replace(&format!("{{{name}}}"), value.as_str()?);
            }
            let mut server = json!({"url": url});
            if !variables.is_empty() {
                server["variables"] = Value::Object(variables);
            }
            let answer = json!({"server": server});
            return Some((
                JsonValue::parse(answer.to_string()).ok()?,
                origin_of(&expanded),
            ));
        }
        let base = "https://retry.example.test/base";
        let answer = json!({"server": {"baseUrl": base}});
        return Some((JsonValue::parse(answer.to_string()).ok()?, origin_of(base)));
    }
    let alternatives = sdk::alternatives(challenge);
    let alternative = alternatives
        .iter()
        .find(|a| !sdk::selected(a).is_empty())
        .or_else(|| alternatives.first())?;
    let mut answer = Map::new();
    let server = schema["properties"]["server"]
        .get("const")
        .or_else(|| alternative["properties"]["server"].get("const"));
    if let Some(server) = server {
        answer.insert("server".into(), server.clone());
    }
    answer.insert("security".into(), json!(sdk::selected(alternative)));
    let origin = sdk::credential_origin(alternative);
    if let Some(origin) = &origin {
        let declared = &alternative["properties"]["credentials"]["properties"][origin.as_str()];
        let mut credentials = Map::new();
        for name in sdk::credentials(alternative) {
            let basic = declared["properties"][name.as_str()]["type"] == "object";
            let value = if basic {
                json!({"username": "conformance", "password": SECRET})
            } else {
                json!(SECRET)
            };
            credentials.insert(name, value);
        }
        answer.insert("credentials".into(), json!({origin.as_str(): credentials}));
    }
    Some((
        JsonValue::parse(Value::Object(answer).to_string()).ok()?,
        origin,
    ))
}

/// Why a strict answer to the challenge a vector ends in does not proceed where it names, or
/// `None`. The answer may meet a further challenge, for credentials after a server, which
/// must then name the same destination; it may never be refused, and a request it sends goes
/// to the destination it names, carrying the credentials it supplies.
async fn retry_differs(
    vector: JsonRef<'_>,
    error: &InvocationError,
    host: &impl Fn(JsonRef<'_>) -> Options,
) -> Option<String> {
    let challenge = sdk::challenge(error);
    let Some((answer, destination)) = strict_answer(&challenge) else {
        return Some("the challenge has no answer a strict caller can give".into());
    };
    let retry = match invoke_with(vector, Some(&answer), host).await {
        Ok(retry) => retry,
        Err(why) => return Some(format!("the strict answer {}: {why}", answer.text())),
    };
    let supplies_credentials = answer.get("credentials").is_some();
    match retry.sent.first() {
        Some(request) => {
            let origin = url::Url::parse(&request.target)
                .ok()
                .map(|u| u.origin().ascii_serialization());
            if destination.is_some() && origin != destination {
                return Some(format!(
                    "the strict answer {} sent the request to {} where {} is named",
                    answer.text(),
                    request.target,
                    destination.unwrap_or_default()
                ));
            }
            let carried = request.target.contains(SECRET)
                || request.headers.iter().any(|(_, v)| {
                    let value = String::from_utf8_lossy(v);
                    value.contains(SECRET) || value.starts_with("Basic ")
                });
            if supplies_credentials && !carried {
                return Some(format!(
                    "the strict answer {} sent no credential",
                    answer.text()
                ));
            }
            None
        }
        None => match &retry.terminal {
            Err(again) if again.code() == "CONTEXT_REQUIRED" && !supplies_credentials => {
                let further = sdk::challenge(again);
                let named: Vec<_> = sdk::alternatives(&further)
                    .iter()
                    .filter_map(sdk::credential_origin)
                    .collect();
                match (&destination, named.first()) {
                    (Some(destination), Some(named)) if named != destination => Some(format!(
                        "the strict answer {} asks for credentials for {named} where {destination} is named",
                        answer.text()
                    )),
                    _ => None,
                }
            }
            terminal => Some(format!(
                "the strict answer {} ends {:?} with no request",
                answer.text(),
                terminal.as_ref().err().map(InvocationError::code)
            )),
        },
    }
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
    if string(vector, "id").as_deref() == Some("Q438") {
        let first = &run.sent[0];
        if !first.requires_content_length
            || first
                .headers
                .iter()
                .any(|(name, _)| matches!(name.as_str(), "accept-encoding" | "content-length"))
        {
            return Err(
                "the adapter must request length framing and leave both fields to the transport"
                    .into(),
            );
        }
    }
    for (index, (sent, wanted)) in run.sent.iter().zip(&requests).enumerate() {
        if let Some(why) = differs(sent, *wanted) {
            return Err(format!("request {}: {why}", index + 1));
        }
    }
    if let Some(fields) = vector.get("fieldAssertions") {
        for field in fields.members().into_iter().flatten() {
            let name = field.name.as_str().unwrap().to_ascii_lowercase();
            let value = octets(&field.value.as_str().unwrap());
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
        let Ok(exact) = JsonValue::parse(&body[..]) else {
            return Err("the response holding the exact number is not one JSON text".into());
        };
        return match (&run.terminal, run.values.as_slice()) {
            (Ok(()), [value]) if value.semantic_eq(&exact) == Some(true) => Ok(()),
            _ => Err("the exact number is not kept".into()),
        };
    }
    compare_terminal(run, expected, vector).map_or(Ok(()), Err)
}

/// Classify one vector under the provider's options `host` gives for it, the strict retry
/// and the refusal's reason included.
async fn classify(
    vector: JsonRef<'_>,
    requests: bool,
    classes: &mut BTreeSet<&'static str>,
    host: &impl Fn(JsonRef<'_>) -> Options,
) -> Class {
    let run = match invoke_with(vector, None, host).await {
        Ok(run) => run,
        Err(why) => return Class::Failed(why),
    };
    if let Some(class) = run.refusal_class {
        classes.insert(class.as_str());
    }
    if let Some(code) = run.profile_refusal {
        return Class::Profile(code.into());
    }
    let checked = if requests {
        request_class(vector, &run)
    } else {
        response_class(vector, &run)
    };
    // A challenge the vector expects is answered strictly once, and must proceed where the
    // answer names.
    let checked = match (checked, &run.terminal) {
        (Ok(()), Err(error)) if error.code() == "CONTEXT_REQUIRED" => {
            retry_differs(vector, error, host).await.map_or(Ok(()), Err)
        }
        (checked, _) => checked,
    };
    match checked {
        Ok(()) => Class::Passed,
        Err(_) if refused_before_sending(&run) => {
            let why = reason(vector, host).await;
            Class::Profile(if why == "call" {
                run.call_refusal.unwrap_or(why)
            } else {
                why
            })
        }
        Err(why) => Class::Failed(why),
    }
}

/// The adapter's own reason for refusing the vector's binding, where it states one: a source
/// check's rejection code, or the code a pull reports for the binding or its target. A
/// binding the adapter can act on was refused at call time, which carries no code.
async fn reason(vector: JsonRef<'_>, host: &impl Fn(JsonRef<'_>) -> Options) -> String {
    use openbindings_kind_description::{
        CheckFailure, CheckResult, CheckSourceRequest, KindError, SourceCheckerExt,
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
    let provider = OpenApi::new(host(vector)).unwrap();
    let data = vector
        .get("obi")
        .and_then(|o| o.at("/sources/api/data"))
        .map(|d| d.to_owned());
    let check = CheckSourceRequest::new(kind, data, None).unwrap();
    match provider.check_source(check, CancellationToken::new()).await {
        Ok(CheckResult::Rejected(rejection)) => {
            return short(&rejection.code().as_str().unwrap());
        }
        Err(KindError::Provider(CheckFailure::Operational(error))) => {
            return error.code().to_owned();
        }
        Ok(CheckResult::Checked(_)) => {}
        _ => return "source-check".into(),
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
            "binding-data-invalid"
                | "additional-method-unimplemented"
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
        .into_owned();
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
    let mut classes = BTreeSet::new();
    let mut unproven = Vec::new();
    let (mut passed, mut profile, mut known, mut failed) = (0, 0, 0, 0);
    // Differences that no coverage line or blessing accounts for.
    let mut required = corpus
        .format
        .map(|format| format_differs(corpus, format))
        .unwrap_or_default();
    for (file, requests) in [(corpus.requests, true), (corpus.responses, false)] {
        let vectors = JsonValue::parse(file).unwrap();
        for vector in vectors.view().elements().unwrap() {
            let id = string(vector, "id").unwrap().into_owned();
            // A member left unread would let its vector pass without being tested.
            let mut unapplied = Vec::new();
            for at in unread_members(vector, requests) {
                let name = at.rsplit('/').next().unwrap_or_default();
                match NOT_APPLIED.iter().find(|(member, ..)| *member == name) {
                    Some(row) => unapplied.push(row),
                    None => required.push(format!("{id}: the runner does not read {at}")),
                }
            }
            if !requests && corpus.format.is_some() {
                let differences = response_differences(vector).await;
                if differences.is_empty() {
                    passed += 1;
                } else {
                    failed += 1;
                    required.extend(differences.into_iter().map(|d| format!("{id}: {d}")));
                }
                if recorded.contains_key(&id) {
                    required.push(format!(
                        "{id} is a response vector, which the coverage file never records"
                    ));
                }
                continue;
            }
            let class = classify(vector, requests, &mut classes, &options).await;
            for (member, passing, why) in unapplied {
                if matches!(class, Class::Passed) {
                    unproven.push((id.clone(), *member, *why));
                }
                if matches!(class, Class::Passed) != passing.contains(&id.as_str()) {
                    required.push(format!(
                        "{id}: the runner cannot apply {member}, and NOT_APPLIED is wrong on \
                         whether the vector passes all the same"
                    ));
                }
            }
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
                    Some(old)
                        if old.class == "known" && old.reason == *why && !old.note.is_empty() =>
                    {
                        known += 1;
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
    if corpus.name == CORPUS_31.name {
        assert_eq!(
            classes,
            BTreeSet::from([
                "notValid",
                "unusable",
                "excluded",
                "cannotBeSent",
                "notSupported"
            ])
        );
    }
    let seen: BTreeSet<&str> = lines.iter().map(|l| l.id.as_str()).collect();
    for id in recorded.keys() {
        if !seen.contains(id.as_str())
            && !problems
                .iter()
                .chain(&required)
                .any(|p| p.starts_with(id.as_str()))
        {
            problems.push(format!(
                "{id} is in the coverage file but not in the corpus"
            ));
        }
    }
    println!(
        "{} conformance corpus: {passed} passed, {profile} profile, {known} known, {failed} failed",
        corpus.name
    );
    // Nothing is rewritten while one of these remains, blessed or not.
    assert!(
        required.is_empty(),
        "{} differences in the {} corpus that no coverage line accounts for:\n{}\n\
         {} differences from its coverage file:\n{}",
        required.len(),
        corpus.name,
        required.join("\n"),
        problems.len(),
        problems.join("\n")
    );
    let notes = pass_notes(&unproven);
    let stated: Vec<&str> = (corpus.coverage.lines())
        .filter(|line| line.starts_with("# ") && line.contains(" passes without "))
        .collect();
    if stated != notes {
        problems.push(format!(
            "the notes on vectors that pass without a member are not\n{}",
            notes.join("\n")
        ));
    }
    // The READMEs state these totals, so they never go stale.
    problems.extend(check_totals(corpus.label, passed, profile, known, failed));
    if std::env::var_os("CONFORMANCE_BLESS").is_some() {
        let mut text = String::from(
            "# The conformance corpus vectors this adapter does not pass, one per line:\n\
             # <vector> <class> <the adapter's reason> [-- note]\n\
             # A reason is a source check's or a pull's code for the binding, or `call` for a\n\
             # refusal at call time, which carries no code; its note says why. `needs client\n\
             # change:` names the change to the HTTP client a vector waits on. `known`\n\
             # records the exact difference for an adapter gap.\n\
             # Written by tests/conformance.rs under CONFORMANCE_BLESS=1.\n",
        );
        for note in &notes {
            text.push_str(note);
            text.push('\n');
        }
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

/// Where a vector lists no choices, the challenge keeps to the login the context elects. One that
/// also asks for a login the context holds a credential for differs, as in Q428.
#[test]
fn a_challenge_keeps_to_the_elected_login() {
    let origin = "https://api.example";
    let vector = JsonValue::parse(format!(
        r#"{{"context":{{"security":["a"],"credentials":{{"{origin}":{{"b":"x"}}}}}},"inputEvents":[{{"close":true}}]}}"#
    ))
    .unwrap();
    let requires = JsonValue::parse(format!(
        r#"{{"credentialOrigin":"{origin}","credentialSchemes":["a"]}}"#
    ))
    .unwrap();
    let differs = |login: &[&str]| {
        let schema = serde_json_compat::json!({
            "properties":{"security":{"items":{"enum":login}},
                "credentials":{"properties":{(origin):{"required":login}}}},
            "required":["security","credentials"]});
        let data = serde_json_compat::json!({"message":"Which login?","schema":schema}).to_string();
        let error = InvocationError::new("CONTEXT_REQUIRED", JsonValue::parse(data).ok()).unwrap();
        requirement_differs(Some(requires.view()), &error, vector.view())
    };
    assert_eq!(differs(&["a"]), None);
    let why = differs(&["a", "b"]).expect("another login is asked for");
    assert!(why.contains("the context elects"), "{why}");
}

/// A choice that forgets a credential of its own differs, although the other choice asks for
/// none, so nothing that all choices ask for is missing.
#[test]
fn each_login_choice_is_compared_by_itself() {
    let origin = "https://api.example";
    let vector = |credentials: &str| {
        JsonValue::parse(format!(
            r#"{{"context":{{"credentials":{{"{origin}":{credentials}}}}},"inputEvents":[{{"close":true}}]}}"#
        ))
        .unwrap()
    };
    let requires = JsonValue::parse(format!(
        r#"{{"credentialOrigin":"{origin}","securityChoices":[["a","b"],[]]}}"#
    ))
    .unwrap();
    let challenge = |asked: &[&str]| {
        let schema = serde_json_compat::json!({"oneOf":[
            {"properties":{"security":{"items":{"enum":["a","b"]}},
                "credentials":{"properties":{(origin):{"required":asked}}}},
             "required":["security","credentials"]},
            {"properties":{"security":{"const":[]}},"required":["security"]}
        ]});
        let data = serde_json_compat::json!({"message":"Which login?","schema":schema}).to_string();
        InvocationError::new("CONTEXT_REQUIRED", JsonValue::parse(data).ok()).unwrap()
    };
    let differs = |asked: &[&str], credentials: &str| {
        let vector = vector(credentials);
        requirement_differs(Some(requires.view()), &challenge(asked), vector.view())
    };
    assert_eq!(differs(&["a", "b"], "{}"), None);
    assert_eq!(differs(&["b"], r#"{"a":"held"}"#), None);
    let why = differs(&["b"], "{}").expect("the first choice forgot its key");
    assert!(why.contains("does not ask for \"a\""), "{why}");

    // A field that the input supplies is not asked for. An undefined value supplies one in
    // Swagger 2.0 and under `content` alone (OA31-061, OA31-130).
    let asks = |swagger: bool, asked: &[&str], declared: &str, value: &str| {
        let key = |name: &str| format!(r#"{{"type":"apiKey","in":"header","name":"{name}"}}"#);
        let (login, input) = if swagger {
            (r#"{"type":"basic"}"#.to_owned(), "authorization")
        } else {
            (key("X-A"), "x-a")
        };
        let schemes = format!(r#"{{"a":{login},"b":{}}}"#, key("X-B"));
        let name = if swagger { "Authorization" } else { "X-A" };
        let schemes = if swagger {
            format!(r#""securityDefinitions":{schemes}"#)
        } else {
            format!(r#""components":{{"securitySchemes":{schemes}}}"#)
        };
        let input = serde_json_compat::json!(format!(r#"{{"header":{{"{input}":{value}}}}}"#));
        let vector = format!(
            r##"{{"obi":{{"sources":{{"api":{{"data":{{"document":{{{schemes},
                "shared":{{"in":"header","name":"{name}",{declared}}},
                "paths":{{"/x":{{"get":{{"parameters":[{{"$ref":"#/shared"}}]}}}}}}}}}}}}}},
            "bindings":{{"call.api":{{"data":{{"path":"/x","method":"get"}}}}}}}},
            "inputEvents":[{{"valueJson":{input}}},{{"close":true}}]}}"##
        );
        let vector = JsonValue::parse(vector).unwrap();
        requirement_differs(Some(requires.view()), &challenge(asked), vector.view())
    };
    let (schema, content) = (
        r#""schema":{}"#,
        r#""content":{"application/json":{"schema":{}}}"#,
    );
    for (swagger, declared, value, fills) in [
        (true, r#""type":"string""#, r#""Custom x""#, true),
        (true, r#""type":"string""#, "null", true),
        (false, schema, r#""k""#, true),
        (false, schema, "null", false),
        (false, schema, "[]", false),
        (false, content, "null", true),
    ] {
        let case = format!("{swagger} {declared} {value}");
        let both = asks(swagger, &["a", "b"], declared, value);
        let one = asks(swagger, &["b"], declared, value);
        let (right, wrong, said) = if fills {
            (one, both, "asks for \"a\", whose field the input supplies")
        } else {
            (both, one, "does not ask for \"a\"")
        };
        assert_eq!(right, None, "{case}");
        let why = wrong.expect(&case);
        assert!(why.contains(said), "{case}: {why}");
    }
}

/// A member the runner does not know is named wherever a vector may hold it, so no vector can
/// pass on a condition that the runner leaves out.
#[test]
fn a_member_the_runner_does_not_know_is_named() {
    let request = r#"{"id":"Q","NEW0":1,"host":{"NEW1":1},"inputEvents":[{"close":true,"NEW2":1}],
        "responses":[{"status":200,"NEW3":1}],"resources":{"https://a.example/x":{"NEW4":1}},
        "expectedRequestsSent":1,"expected":{"NEW5":1,"operationRequests":[{"method":"GET","NEW6":1}],
        "terminal":{"NEW7":1,"requires":{"NEW8":1,"server":{"NEW9":1}}}}}"#;
    let response = r#"{"id":"S","NEW0":1,"fieldAssertions":{},"host":{"NEW1":1},
        "inputEvents":[{"close":true},{"close":true}],"responses":[{"status":200},{"NEW2":1}],
        "expected":{"outcome":"success","NEW3":1,"requires":{"NEW4":1,"server":{"NEW5":1}}}}"#;
    let unread = |text: &str, requests| {
        let vector = JsonValue::parse(text).unwrap();
        let mut unread = unread_members(vector.view(), requests);
        unread.sort();
        unread
    };
    assert_eq!(
        unread(request, true),
        [
            "/NEW0",
            "/expected/NEW5",
            "/expected/operationRequests/0/NEW6",
            "/expected/terminal/NEW7",
            "/expected/terminal/requires/NEW8",
            "/expected/terminal/requires/server/NEW9",
            "/expectedRequestsSent",
            "/host/NEW1",
            "/inputEvents/0/NEW2",
            "/resources/https://a.example/x/NEW4",
            "/responses/0/NEW3",
        ]
    );
    assert_eq!(
        unread(response, false),
        [
            "/NEW0",
            "/expected/NEW3",
            "/expected/requires/NEW4",
            "/expected/requires/server/NEW5",
            "/fieldAssertions",
            "/host/NEW1",
            "/inputEvents, which closes before its last event",
            "/responses/1/NEW2",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_openapi_31_conformance_corpus() {
    run(&CORPUS_31).await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_openapi_20_delta_corpus() {
    run(&CORPUS_20).await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_openapi_30_delta_corpus() {
    run(&CORPUS_30).await;
}

/// The 3.2 corpus's response vectors expect each sequence record as its own value
/// (OA32-034), which [`KIND_32`] delivers.
#[tokio::test(flavor = "current_thread")]
async fn the_openapi_32_delta_corpus() {
    assert_eq!(KIND_32, "local.openapi-3.2.r4");
    run(&CORPUS_32).await;
}

/// Why a corpus's files are not exactly the vectors its `format.json` counts, each once: a
/// file holding another number of vectors, or an identifier that names more than one vector.
fn format_differs(corpus: &Corpus, format: &str) -> Vec<String> {
    let format = JsonValue::parse(format).unwrap();
    let mut problems = Vec::new();
    let mut ids = BTreeSet::new();
    for (name, file) in [
        ("requests.json", corpus.requests),
        ("responses.json", corpus.responses),
    ] {
        let counted: usize = format
            .view()
            .at(&format!("/files/{name}"))
            .unwrap_or_else(|| panic!("format.json counts {name}"))
            .text()
            .parse()
            .unwrap();
        let vectors = JsonValue::parse(file).unwrap();
        let mut present = 0;
        for vector in vectors.view().elements().unwrap() {
            present += 1;
            let id = string(vector, "id").unwrap_or_default().into_owned();
            if !ids.insert(id.clone()) {
                problems.push(format!("{id} names more than one vector"));
            }
        }
        if present != counted {
            problems.push(format!(
                "format.json counts {counted} vectors in {name} where {present} are present"
            ));
        }
    }
    problems
}

/// The members that this runner cannot apply to this implementation: each with why, and the
/// vectors that pass all the same. Any other vector that passes with one fails the run, since
/// its pass may show nothing.
const NOT_APPLIED: &[(&str, &[&str], &str)] = &[
    (
        "clientCertificateOrigins",
        &["Q30-041", "Q30-042", "Q224", "Q270"],
        "This implementation holds no client certificate. In these vectors no usable or elected \
         login takes one.",
    ),
    (
        "expectedClientCertificateOrigins",
        &["Q224"],
        "This implementation presents no certificate, and the vector expects none.",
    ),
    (
        "cookieJar",
        &["Q223"],
        "This host keeps no cookies. The adapter's own request holds none.",
    ),
    (
        "unsupportedSchemaDialects",
        &["Q264", "Q463", "Q32-157", "Q32-159"],
        "The implementation's own dialects are fixed, and it does not know these either.",
    ),
    (
        "binary64StringCast",
        &["Q327"],
        "The implementation's own evaluator casts through binary64.",
    ),
    (
        "boundedEvaluationFails",
        &[],
        "The evaluator's limits are fixed.",
    ),
    (
        "maxResponseDepth",
        &["S122"],
        "One depth limit holds for the description and the response, so the runner sets none. \
         The pass shows little: the content is read, and the vector's constant gives the same value.",
    ),
    (
        "trailers",
        &["S038"],
        "The client's response has no place for trailers, so none can reach a value.",
    ),
    (
        "sourceRepresentation",
        &["Q184"],
        "The vector's document already writes the keys in another order than `Accept`.",
    ),
];

/// The coverage file's lines on the vectors of `rows` that pass although the runner leaves a
/// member of theirs out, in the corpus's order.
fn pass_notes(rows: &[(String, &str, &str)]) -> Vec<String> {
    rows.iter()
        .map(|(id, member, why)| format!("# {id} passes without {member}. {why}"))
        .collect()
}

/// The members of a vector of `requests.json` or `responses.json` that this runner does not
/// read, each as a pointer. `case` and `rules` only describe the vector. `resourceReads` traces
/// retrievals, and this host never retrieves: it holds the copies the vector supplies, so there
/// is no trace to compare. `host.exactNumberUnavailable` names numbers a host cannot hold, which
/// this host can: [`exact_numbers_differ`] and [`response_class`] read it.
fn unread_members(vector: JsonRef<'_>, requests: bool) -> Vec<String> {
    const VECTOR: &[&str] = &[
        "id",
        "case",
        "rules",
        "obi",
        "inputEvents",
        "context",
        "responses",
        "resources",
        "resourceReads",
        "expected",
        "expectedRequestsSent",
        "host",
    ];
    const REQUEST_VECTOR: &[&str] = &[
        "id",
        "case",
        "rules",
        "obi",
        "inputEvents",
        "context",
        "responses",
        "resources",
        "resourceReads",
        "expected",
        "fieldAssertions",
        "host",
    ];
    const HOST: &[&str] = &[
        "mayResendUnreported",
        "deniedResolvedUrls",
        "contentDecoders",
        "redirectLimit",
        "maxDescriptionBytes",
        "maxResponseBytes",
        "proxiedOrigins",
        "exactNumberUnavailable",
    ];
    const EXPECTED: &[&str] = &["outcome", "code", "valuesJson", "requires"];
    const TERMINAL: &[&str] = &["outcome", "code", "valuesJson", "requires", "refusal"];
    const TRACE: &[&str] = &["operationRequests", "terminal"];
    const SENT: &[&str] = &["method", "targetUri", "headers", "bodyHex"];
    const SERVER: &[&str] = &[
        "requireBaseUrl",
        "allowBaseUrl",
        "declaredUrls",
        "requireVariables",
    ];
    const REQUIRES: &[&str] = &[
        "server",
        "credentialOrigin",
        "securityChoices",
        "credentialGroups",
        "credentialSchemes",
        "retainSecurity",
        "responseDerivedData",
        "credentialDerivedData",
    ];
    const REPLY: &[&str] = &[
        "status",
        "headers",
        "bodyHex",
        "complete",
        "observable",
        "end",
    ];
    const EVENT: &[&str] = &["valueJson", "close"];
    let mut objects = vec![
        (
            String::new(),
            Some(vector),
            if requests { REQUEST_VECTOR } else { VECTOR },
        ),
        ("/host".to_owned(), vector.get("host"), HOST),
        (
            "/expected".to_owned(),
            vector.get("expected"),
            if requests { TRACE } else { EXPECTED },
        ),
    ];
    let end = if requests {
        "/expected/terminal"
    } else {
        "/expected"
    };
    if requests {
        objects.push((end.to_owned(), vector.at(end), TERMINAL));
        let sent = vector.at("/expected/operationRequests");
        let sent = sent.and_then(|s| s.elements()).into_iter().flatten();
        for (index, request) in sent.enumerate() {
            let at = format!("/expected/operationRequests/{index}");
            objects.push((at, Some(request), SENT));
        }
    }
    for (at, read) in [("requires", REQUIRES), ("requires/server", SERVER)] {
        let at = format!("{end}/{at}");
        let object = vector.at(&at);
        objects.push((at, object, read));
    }
    let responses = vector.get("responses").and_then(|r| r.elements());
    for (index, reply) in responses.into_iter().flatten().enumerate() {
        objects.push((format!("/responses/{index}"), Some(reply), REPLY));
    }
    let events: Vec<JsonRef<'_>> = vector
        .get("inputEvents")
        .and_then(|e| e.elements())
        .into_iter()
        .flatten()
        .collect();
    for (index, event) in events.iter().enumerate() {
        objects.push((format!("/inputEvents/{index}"), Some(*event), EVENT));
    }
    for resource in vector
        .get("resources")
        .and_then(|r| r.members())
        .into_iter()
        .flatten()
    {
        let uri = resource.name.as_str().unwrap();
        objects.push((format!("/resources/{uri}"), Some(resource.value), REPLY));
    }
    let mut unread = vec![];
    for (at, object, read) in objects {
        for member in object.and_then(|o| o.members()).into_iter().flatten() {
            let name = member.name.as_str().unwrap();
            if !read.contains(&&*name) {
                unread.push(format!("{at}/{name}"));
            }
        }
    }
    // The runner sends every value, then closes input once or leaves it open.
    if let Some((_, before)) = events.split_last()
        && before.iter().any(|event| event.get("close").is_some())
    {
        unread.push("/inputEvents, which closes before its last event".into());
    }
    unread
}

/// Why a response vector's expectation cannot be compared exactly, or `None`: an outcome the
/// format does not name, a code that disagrees with its outcome, or values that are missing
/// or not JSON texts.
fn expectation_unreadable(expected: JsonRef<'_>) -> Option<String> {
    const OUTCOMES: [&str; 6] = [
        "success",
        "refused",
        "contextRequired",
        "exchangeFailure",
        "cancelled",
        "unsuccessful",
    ];
    let Some(outcome) = string(expected, "outcome") else {
        return Some("the expectation states no outcome".into());
    };
    if !OUTCOMES.contains(&&*outcome) {
        return Some(format!("the outcome {outcome} is not one the format names"));
    }
    let Some(code) = expected.get("code") else {
        return Some("the expectation states no code".into());
    };
    match (outcome == "success", code.as_str()) {
        (true, None) if code.text() == "null" => {}
        (true, _) | (false, None) => {
            return Some(format!("{outcome} with the code {}", code.text()));
        }
        (false, Some(stated)) => {
            let realized = expected_code(expected);
            if realized.as_deref() != Some(&*stated) {
                return Some(format!(
                    "{outcome} with the code {stated} where it is realized as {}",
                    realized.unwrap_or_default()
                ));
            }
        }
    }
    let Some(values) = expected.get("valuesJson").and_then(|v| v.elements()) else {
        return Some("the expectation lists no valuesJson".into());
    };
    for value in values {
        if !value
            .as_str()
            .is_some_and(|text| JsonValue::parse(&*text).is_ok())
        {
            return Some(format!("the value {} is not a JSON text", value.text()));
        }
    }
    None
}

/// Every difference of a response vector that must pass, none when it passes. Nothing counts
/// as profile or known. Its request count, terminal outcome and values are compared on their
/// own, so a failure that keeps a prefix of values (OA32-034) shows every difference, and a
/// challenge's strict answer must proceed. The vector may hold only members this runner
/// reads, and an expectation it can compare exactly. A vector whose host cannot hold a
/// number exactly is compared under [`exact_numbers_differ`] instead.
async fn response_differences(vector: JsonRef<'_>) -> Vec<String> {
    let mut differences: Vec<String> = unread_members(vector, false)
        .into_iter()
        .map(|at| format!("the runner does not read {at}"))
        .collect();
    let Some(expected) = vector.get("expected") else {
        differences.push("the vector states no expectation".into());
        return differences;
    };
    differences.extend(expectation_unreadable(expected));
    if !differences.is_empty() {
        return differences;
    }
    let run = match invoke(vector).await {
        Ok(run) => run,
        Err(why) => return vec![why],
    };
    if run.sent.iter().any(|s| !s.after_close) {
        differences.push("a request was sent before input closed".into());
    }
    if let Some(count) = vector.get("expectedRequestsSent") {
        let count: usize = count.text().parse().unwrap();
        if run.sent.len() != count {
            differences.push(format!(
                "{} requests sent where {count} are expected",
                run.sent.len()
            ));
        }
    }
    // A host that cannot hold a number exactly is not this one, which can: the primary rule
    // applies in place of the outcome the vector states for that host.
    if let Some(numerals) = vector.at("/host/exactNumberUnavailable") {
        differences.extend(exact_numbers_differ(&run, expected, numerals));
        return differences;
    }
    let outcome = outcome_differs(&run, expected, vector);
    let matched = outcome.is_none();
    differences.extend(outcome);
    differences.extend(values_differ(&run, expected));
    if matched
        && let Err(error) = &run.terminal
        && error.code() == "CONTEXT_REQUIRED"
    {
        differences.extend(retry_differs(vector, error, &options).await);
    }
    differences
}

/// Why a run on this host, which holds every number exactly, does not keep the `numerals` a
/// vector's host cannot hold, each a difference. The primary rule applies in place of the
/// outcome `expected` states for that host: success, the values it lists, which that host
/// keeps before it fails, as a prefix, and each number's exact value, not its binary64
/// rounding, in a value after that prefix. What else the later values hold is not compared
/// here: a test states them for each such vector.
fn exact_numbers_differ(run: &Run, expected: JsonRef<'_>, numerals: JsonRef<'_>) -> Vec<String> {
    let mut differences = vec![];
    if let Err(error) = &run.terminal {
        differences.push(format!(
            "outcome {} where a host that holds every number succeeds",
            error.code()
        ));
    }
    let prefix: Vec<JsonValue> = expected
        .get("valuesJson")
        .and_then(|v| v.elements())
        .into_iter()
        .flatten()
        .map(|v| JsonValue::parse(&*v.as_str().unwrap()).unwrap())
        .collect();
    if prefix.len() > run.values.len()
        || prefix
            .iter()
            .zip(&run.values)
            .any(|(a, b)| a.semantic_eq(b) != Some(true))
    {
        differences.push(format!(
            "values {:?} do not begin with {:?}",
            run.values.iter().map(|v| v.text()).collect::<Vec<_>>(),
            prefix.iter().map(|v| v.text()).collect::<Vec<_>>()
        ));
    }
    let later = run.values.get(prefix.len()..).unwrap_or_default();
    for numeral in numerals.elements().into_iter().flatten() {
        let numeral = numeral.as_str().unwrap_or_default();
        let exact = JsonValue::parse(&*numeral).ok();
        let rounded = numeral
            .parse::<f64>()
            .ok()
            .and_then(|n| JsonValue::parse(n.to_string()).ok());
        match (exact, rounded) {
            (Some(exact), Some(rounded)) if exact.semantic_eq(&rounded) == Some(false) => {
                if !later.iter().any(|value| holds(value.view(), &exact)) {
                    differences.push(format!(
                        "no value after the kept prefix holds {numeral} exactly"
                    ));
                }
            }
            _ => differences.push(format!(
                "{numeral:?} is not a number binary64 cannot hold exactly"
            )),
        }
    }
    differences
}

/// Whether `value` holds a number equal to `number`, at any depth.
fn holds(value: JsonRef<'_>, number: &JsonValue) -> bool {
    if let Some(mut elements) = value.elements() {
        return elements.any(|element| holds(element, number));
    }
    if let Some(mut members) = value.members() {
        return members.any(|member| holds(member.value, number));
    }
    value.to_owned().semantic_eq(number) == Some(true)
}

/// S32-060 scripts a host that cannot hold an event's exact retry: it keeps the earlier
/// event's value, then fails. This implementation holds the retry, so the event stream's
/// primary rule applies: each dispatched block gives an event object of its own members,
/// the second with the exact retry, and the exchange succeeds after its one request. Those
/// values are stated here from the vector's octets under the format's event stream rules,
/// read by no parser, and the octets are checked so a changed vector cannot keep them. It
/// is the only 3.2 response vector with such a host; another needs its values stated too.
#[tokio::test(flavor = "current_thread")]
async fn s32_060_keeps_the_exact_retry_on_a_host_that_holds_it() {
    const STREAM: &[u8] = b"data: a\n\nretry: 9007199254740993\ndata: b\n\n";
    const RETRY: &str = "9007199254740993";
    // The binary64 value nearest the retry, 2^53.
    const ROUNDED: &str = "9007199254740992";
    const CAPABLE: &str = r#"{"outcome":"success","code":null,"valuesJson":["{\"data\":\"a\"}","{\"retry\":9007199254740993,\"data\":\"b\"}"]}"#;
    let corpus = JsonValue::parse(CORPUS_32.responses).unwrap();
    let limited: Vec<Cow<'_, str>> = corpus
        .view()
        .elements()
        .unwrap()
        .filter(|v| v.at("/host/exactNumberUnavailable").is_some())
        .filter_map(|v| string(v, "id"))
        .collect();
    assert_eq!(limited, ["S32-060"]);
    let vector = corpus
        .view()
        .elements()
        .unwrap()
        .find(|v| string(*v, "id").as_deref() == Some("S32-060"))
        .unwrap();
    let numerals: Vec<Cow<'_, str>> = vector
        .at("/host/exactNumberUnavailable")
        .and_then(|n| n.elements())
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .collect();
    assert_eq!(numerals, [RETRY]);
    let responses: Vec<Reply> = vector
        .get("responses")
        .and_then(|r| r.elements())
        .into_iter()
        .flatten()
        .map(reply)
        .collect();
    let [response] = &responses[..] else {
        panic!(
            "S32-060 scripts {} responses where one is stated",
            responses.len()
        );
    };
    assert_eq!(
        (
            response.status,
            response.complete,
            response.observable,
            response.abandon
        ),
        (200, true, true, false)
    );
    assert_eq!(
        response.headers,
        [("Content-Type".to_owned(), b"text/event-stream".to_vec())]
    );
    assert_eq!(response.body, STREAM);

    let run = invoke(vector).await.unwrap();
    assert_eq!(run.sent.len(), 1, "an event stream is never reconnected");
    assert!(
        run.terminal.is_ok(),
        "{:?}",
        run.terminal.as_ref().err().map(InvocationError::code)
    );
    let capable = JsonValue::parse(CAPABLE).unwrap();
    assert_eq!(compare_terminal(&run, capable.view(), vector), None);

    // The exact retry, not its binary64 rounding, which the comparison tells apart.
    assert_eq!(
        RETRY.parse::<f64>().unwrap(),
        ROUNDED.parse::<f64>().unwrap()
    );
    let exact = JsonValue::parse(RETRY).unwrap();
    let rounded = JsonValue::parse(ROUNDED).unwrap();
    assert_eq!(exact.semantic_eq(&rounded), Some(false));
    let retry = run
        .values
        .get(1)
        .and_then(|value| value.view().at("/retry"))
        .map(|retry| retry.to_owned())
        .expect("the second event holds its retry");
    assert_eq!(retry.semantic_eq(&exact), Some(true));
    assert_eq!(retry.semantic_eq(&rounded), Some(false));

    // The corpus run's check for such a host agrees.
    assert_eq!(response_differences(vector).await, Vec::<String>::new());
}

/// Q100 and Q221 reference external Path Items and Q166 external Response objects, in
/// resources that say nothing of their own layout. A host that knows each resource's layout
/// supplies it with the bytes, and each vector then passes under its own assertions, the
/// strict answer to Q221's challenge included. Without it, each is refused before any
/// request, as the coverage file records; the corpus run itself supplies no layout.
#[tokio::test(flavor = "current_thread")]
async fn a_host_supplied_layout_types_external_objects() {
    use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
    let corpus = JsonValue::parse(CORPUS_31.requests).unwrap();
    for (id, uri, kind, pointers) in [
        (
            "Q100",
            "https://docs.example/spec/pieces/part.json",
            ReferenceKind::PathItem,
            &["/item"][..],
        ),
        (
            "Q221",
            "https://cdn.example/pieces/item.json",
            ReferenceKind::PathItem,
            &["/item"][..],
        ),
        (
            "Q166",
            "https://docs.example/spec/replies.json",
            ReferenceKind::Response,
            &["/a", "/b"][..],
        ),
    ] {
        let vector = corpus
            .view()
            .elements()
            .unwrap()
            .find(|v| string(*v, "id").as_deref() == Some(id))
            .unwrap();
        assert!(
            vector.get("resources").and_then(|r| r.get(uri)).is_some(),
            "{id} supplies {uri}"
        );
        let layout = pointers
            .iter()
            .fold(ResourceLayout::new(), |layout, pointer| {
                layout.protocol(*pointer, kind, Edition::OpenApi31)
            });
        let layouts = [(uri, layout)];
        let laid_out = |vector: JsonRef<'_>| options_with(vector, &layouts);
        let mut classes = BTreeSet::new();
        assert_eq!(
            classify(vector, true, &mut classes, &laid_out).await,
            Class::Passed,
            "{id}"
        );
        let run = invoke(vector).await.unwrap();
        assert!(refused_before_sending(&run), "{id}");
        let mut recorded = CORPUS_31.coverage.lines().filter_map(Line::parse);
        let recorded = recorded.find(|line| line.id == id).unwrap();
        assert_eq!(
            classify(vector, true, &mut classes, &options).await,
            Class::Profile(recorded.reason),
            "{id}"
        );
    }
}

/// Q186 computes the binary64 with the longest numeral, written without an exponent
/// (OA31-050), a sign aside. The default `limits.number_conversion_chars` holds it with its
/// sign and no more. A host whose limit is that numeral's length sends the vector's request
/// exactly. One character less, or a smaller limit, refuses before any request.
#[tokio::test(flavor = "current_thread")]
async fn q186_is_sent_exactly_when_the_numeral_limit_holds_its_numeral() {
    let corpus = JsonValue::parse(CORPUS_31.requests).unwrap();
    let vector = corpus
        .view()
        .elements()
        .unwrap()
        .find(|v| string(*v, "id").as_deref() == Some("Q186"))
        .unwrap();
    let expected: Vec<(Cow<'_, str>, Cow<'_, str>)> = vector
        .get("expected")
        .and_then(|e| e.get("operationRequests"))
        .and_then(|r| r.elements())
        .into_iter()
        .flatten()
        .map(|r| {
            (
                string(r, "method").unwrap(),
                string(r, "targetUri").unwrap(),
            )
        })
        .collect();
    let (_, target) = &expected[0];
    let (_, numeral) = target.split_once("?q=").unwrap();
    let default = Options::default().limits.number_conversion_chars;
    assert_eq!(numeral.len() + "-".len(), default, "{numeral}");
    let limited = |chars: usize| {
        move |vector: JsonRef<'_>| {
            let mut options = options(vector);
            options.limits.number_conversion_chars = chars;
            options
        }
    };
    let run = invoke_with(vector, None, &limited(numeral.len()))
        .await
        .unwrap();
    assert_eq!(request_class(vector, &run), Ok(()));
    let sent: Vec<(Cow<'_, str>, Cow<'_, str>)> = run
        .sent
        .iter()
        .map(|sent| (sent.method.as_str().into(), sent.target.as_str().into()))
        .collect();
    assert_eq!(sent, expected);
    assert!(run.terminal.is_ok());
    for (host, run) in [
        (
            "one character short",
            invoke_with(vector, None, &limited(numeral.len() - 1)).await,
        ),
        (
            "half the default",
            invoke_with(vector, None, &limited(default / 2)).await,
        ),
    ] {
        let run = run.unwrap();
        assert!(refused_before_sending(&run), "{host}");
        assert_eq!(
            run.call_refusal.as_deref(),
            Some("parameter-value-unsendable"),
            "{host}"
        );
        assert_eq!(
            run.refusal_class,
            Some(RefusalClass::NotSupported),
            "{host}"
        );
    }
}

/// The scripted host supplies a redirected resource only with the final bytes it read, once
/// at the URI finally read with each URI requested that led there as an alias, and never
/// the entry's redirect.
#[test]
fn the_host_supplies_a_redirected_resource_only_with_its_final_bytes() {
    use dynamic_openapi_client::graph::DocumentBuilder;
    use openbindings_openapi::{GraphLimits, Limits};
    use serde_json_compat::{Value, json};
    const REQUESTED: &str = "https://docs.example/old/part.json";
    const FINAL: &str = "https://docs.example/new/part.json";
    const ENTRY: &[u8] =
        br#"{"openapi":"3.2.1","info":{"title":"Entry","version":"1"},"paths":{}}"#;
    let read = || json!({"status": 200, "bodyHex": "7b7d"});
    let moved = |to: &str| json!({"status": 302, "headers": [["Location", to]], "bodyHex": ""});
    // Each resource the client admits from the options: its retrieval URI and its other
    // aliases. The redirected resources are those with an alias. The entry is the location
    // document the host supplies, at its location as the adapter adds it, or else its own.
    let admitted = |options: Options| {
        let mut builder = DocumentBuilder::new(Limits::default(), GraphLimits::default());
        let (location, bytes) = options
            .location_documents
            .iter()
            .next()
            .map_or(("https://entry.example/api.json", ENTRY), |(uri, bytes)| {
                (uri.as_str(), &bytes[..])
            });
        let entry = builder
            .add(ResourceInput::at(location, bytes).unwrap())
            .unwrap();
        for resource in options.resources {
            builder.add(resource).unwrap();
        }
        let document = builder.build(entry).unwrap();
        let admitted: Vec<(String, Vec<String>)> = document
            .resources()
            .filter(|resource| resource.id() != entry)
            .map(|resource| {
                let retrieval = resource.retrieval_uri().unwrap().to_owned();
                let aliases = resource
                    .aliases()
                    .filter(|alias| *alias != retrieval)
                    .map(str::to_owned)
                    .collect();
                (retrieval, aliases)
            })
            .collect();
        admitted
    };
    // The redirected resources as sorted (requested, final) pairs, and how many resources
    // are held at their own URI alone.
    let held = |vector: Value| {
        let admitted = admitted(options(
            JsonValue::parse(vector.to_string()).unwrap().view(),
        ));
        let mut redirected: Vec<(String, String)> = admitted
            .iter()
            .flat_map(|(retrieval, aliases)| {
                aliases
                    .iter()
                    .map(move |alias| (alias.clone(), retrieval.clone()))
            })
            .collect();
        redirected.sort();
        let direct = admitted
            .iter()
            .filter(|(_, aliases)| aliases.is_empty())
            .count();
        (redirected, direct)
    };
    let followed = || vec![(REQUESTED.to_owned(), FINAL.to_owned())];
    // Followed, with an absolute or a relative Location; the final bytes are supplied once.
    for location in [FINAL, "../new/part.json"] {
        let vector = json!({"resources": {REQUESTED: moved(location), FINAL: read()}});
        assert_eq!(held(vector), (followed(), 0), "{location}");
    }
    // Withheld by the host's policy, incomplete, absent, past the host's redirect limit or
    // in a loop: no redirected resource.
    for (resources, host, direct) in [
        (
            json!({REQUESTED: moved(FINAL), FINAL: read()}),
            json!({"deniedResolvedUrls": [FINAL]}),
            0,
        ),
        (
            json!({REQUESTED: moved(FINAL), FINAL: {"status": 200, "complete": false, "bodyHex": "7b"}}),
            json!({}),
            0,
        ),
        (json!({REQUESTED: moved(FINAL)}), json!({}), 0),
        (
            json!({REQUESTED: moved(FINAL), FINAL: read()}),
            json!({"redirectLimit": 0}),
            1,
        ),
        (
            json!({REQUESTED: moved(FINAL), FINAL: moved(REQUESTED)}),
            json!({}),
            0,
        ),
    ] {
        let vector = json!({"resources": resources, "host": host});
        assert_eq!(held(vector.clone()), (vec![], direct), "{vector}");
    }
    // A redirected entry location is out of scope: the final copy is held at its own URI.
    let vector = json!({
        "obi": {"sources": {"api": {"data": {"location": REQUESTED}}}},
        "resources": {REQUESTED: moved(FINAL), FINAL: read()}
    });
    assert_eq!(held(vector), (vec![], 1));
    // Several requested URIs reaching one final URI, through a chain or each directly: its
    // bytes are supplied once, with every requested URI as an alias. A second resource at
    // the final URI would fail admission above.
    const OTHER: &str = "https://docs.example/other/part.json";
    let pairs = |requested: &[&str]| {
        let mut pairs: Vec<_> = requested
            .iter()
            .map(|uri| ((*uri).to_owned(), FINAL.to_owned()))
            .collect();
        pairs.sort();
        pairs
    };
    for resources in [
        json!({REQUESTED: moved(OTHER), OTHER: moved("../new/part.json"), FINAL: read()}),
        json!({REQUESTED: moved(FINAL), OTHER: moved(FINAL), FINAL: read()}),
    ] {
        let vector = json!({"resources": resources});
        let supplied = options(JsonValue::parse(vector.to_string()).unwrap().view());
        assert_eq!(supplied.resources.len(), 1, "{vector}");
        assert_eq!(held(vector), (pairs(&[REQUESTED, OTHER]), 0));
    }
    // A chain keeps the host's refusals: a denied hop withholds every URI that passes
    // through it, and a URI past the redirect limit is no alias though a later one is.
    for (host, redirected, direct) in [
        (json!({"deniedResolvedUrls": [OTHER]}), vec![], 1),
        (json!({"redirectLimit": 1}), pairs(&[OTHER]), 0),
    ] {
        let vector = json!({
            "resources": {REQUESTED: moved(OTHER), OTHER: moved(FINAL), FINAL: read()},
            "host": host
        });
        assert_eq!(held(vector.clone()), (redirected, direct), "{vector}");
    }
    // A redirect to the entry location adds no alias and leaves the entry its own bytes,
    // while another redirect is still followed.
    const LOCATION: &str = "https://docs.example/api.json";
    let entry: String = ENTRY.iter().map(|b| format!("{b:02x}")).collect();
    let entry = json!({"status": 200, "bodyHex": entry});
    let vector = json!({
        "obi": {"sources": {"api": {"data": {"location": LOCATION}}}},
        "resources": {
            LOCATION: entry,
            OTHER: moved(LOCATION),
            REQUESTED: moved(FINAL),
            FINAL: read()
        }
    });
    let supplied = options(JsonValue::parse(vector.to_string()).unwrap().view());
    assert_eq!(
        supplied.location_documents.get(LOCATION).map(|b| &b[..]),
        Some(ENTRY)
    );
    assert_eq!(held(vector), (pairs(&[REQUESTED]), 0));
    // Q32-090 itself.
    let corpus = JsonValue::parse(CORPUS_32.requests).unwrap();
    let vector = corpus
        .view()
        .elements()
        .unwrap()
        .find(|v| string(*v, "id").as_deref() == Some("Q32-090"))
        .unwrap();
    assert_eq!(
        admitted(options(vector)),
        [(
            "https://api.example/new/part.json".to_owned(),
            vec!["https://api.example/old/part.json".to_owned()]
        )]
    );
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
    let mixed = |boundary| sent(&[("Content-Type", &format!("multipart/mixed; {boundary}"))]);
    assert_eq!(
        compared_headers(&mixed("boundary=X"), false),
        compared_headers(&mixed("boundary=Y"), false)
    );
    let body = b"--X\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--X--\r\n";
    let other = b"--Y\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--Y--\r\n";
    assert_eq!(parts(body, "X"), parts(other, "Y"));
    assert!(parts(body, "X").is_some_and(|p| p.len() == 1));
    // The boundary of nested content counts as little, and everything else in it does count.
    let nested = |boundary: &str, media: &str, item: &str| {
        let body = format!(
            "--X\r\nContent-Type: {media}; boundary={boundary}\r\n\r\n--{boundary}\r\n\
             Content-Type: text/plain\r\n\r\n{item}\r\n--{boundary}--\r\n\r\n--X--\r\n"
        );
        parts(body.as_bytes(), "X").unwrap()
    };
    let mixed = nested("In", "multipart/mixed", "1");
    assert_eq!(mixed, nested("Other", "multipart/mixed", "1"));
    assert_ne!(mixed, nested("In", "multipart/mixed", "2"));
    assert_ne!(mixed, nested("In", "multipart/related", "1"));
    assert_ne!(mixed, nested("In", "multipart/mixed; type=a", "1"));
    let _ = JsonKind::Null;
}
