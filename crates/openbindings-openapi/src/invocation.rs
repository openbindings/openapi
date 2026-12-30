use crate::{
    Kind, OpenApi, OpenApiDiagnostic, analysis,
    binding::{BindingData, Unacted},
    challenge,
    content::Content,
    context::{Destination, Supplied},
    expression,
    projection::place,
    redirect, request, response,
    sealed::Slot,
    security, server,
    stop::{Refusal, Stop, classified, denied, refused_because},
};
use crate::{Message, Remedy, RequestMediaElection};
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    exact::Value,
    inspect::{MediaType, Method},
    transport::{BodyState, DispatchEvidence, PreparedRequest, ReplayAssurance},
};
use futures_core::Stream;
use openbindings::{JsonValue, Source};
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    InvocationError, ProviderInput, ProviderIo, ProviderOutput,
};
use std::{
    borrow::Cow,
    future::{Future, Ready, ready},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

pub(crate) mod read_only;

/// Application-owned execution of one finite prepared request.
///
/// The adapter waits for closed input, bounds request construction through
/// [`crate::Options`], and calls [`Self::execute`] once for the request and once for
/// each redirect it follows, each a separate call. It derives the request that follows
/// a redirect with [`PreparedRequest::follow_redirect`], at most `Limits::redirects`
/// times (20 by default, and never more than 20), and checks cancellation between hops.
/// A hop reported with a transport failure or a truncated body is not followed. It
/// never replays a request (including after a status or transport failure) and attaches no
/// ambient credentials: only per-attempt credentials the context holds for the
/// destination's canonical origin are supplied, released to that origin alone, and none of
/// them follows a redirect to another origin.
/// These guarantees cover the adapter, not HTTP behavior inside the host.
///
/// Implementations must not follow redirects themselves: disable automatic redirects and
/// ambient authentication (including cookies), apply their own capability admission
/// before dispatch, and preserve the prepared target and headers. Dispatch through
/// [`PreparedRequest::invoke`] with honest
/// [`dynamic_openapi_client::transport::HostCapabilities`] so the client's strict
/// admission runs before the HTTP callback. A capability declaration is not proof that
/// the underlying HTTP client obeys it; the adapter does not obtain or check the host's
/// declaration itself. Report a redirect as the received 3xx with its complete header
/// section, so the adapter can follow it.
///
/// Before sending, [`PreparedRequest::ignored_reference`] says whether the operation holds a
/// `$ref`, which the call ignores (OA31-023). A host shows this to whoever makes the call.
///
/// The kinds let a request be sent again in two cases only: a request whose method is
/// idempotent (RFC 9110 section 9.2.2) when no response to it was received, and any
/// request the protocol shows was not processed (an HTTP/2 `REFUSED_STREAM`, or a stream
/// above a `GOAWAY` frame's last stream identifier). A host whose platform resends only in
/// those cases may admit it with
/// [`PreparedRequest::invoke_with_replay`] and
/// [`ReplayPolicy::AllowHostManaged`](dynamic_openapi_client::transport::ReplayPolicy::AllowHostManaged);
/// any other host disables retries and declares `no_retries`. Since a host-managed resend
/// may have sent the request twice, a 401 to a request whose method is not safe then never
/// asks for credentials: the 401 rule needs the invocation's only transmission, which for
/// such a method only a `no_retries` declaration shows. A safe method requested no effect,
/// so its first-request 401 asks for credentials whatever the host may have resent.
///
/// A host that refuses a request before any I/O, by its destination policy for example,
/// reports [`Outcome::not_dispatched`]: before the first request is sent the invocation is
/// then refused, and after a redirect the exchange fails.
///
/// Destination policy is also a host duty, at every hop: a redirect the adapter follows
/// reaches [`Self::execute`] as a new request, and the host applies its admission and
/// destination policy to it as to any other. Check each network hop, including the
/// resolved addresses after DNS resolution and any proxy connection. Server URLs and
/// redirect locations come from the OpenAPI document and the server and are untrusted;
/// hosts invoking untrusted documents must restrict destinations to prevent SSRF.
/// Declared-server membership and the origins credentials are keyed by do not authorize
/// network access.
///
/// Content codings are a host duty too. The adapter removes no content coding and adds
/// no `Accept-Encoding` header, since browser and Worker Fetch hosts forbid setting it.
/// A host sends an `Accept-Encoding` that names only the codings it removes (`identity`
/// when it removes none), or lets its platform own codings, as Fetch does. It reports
/// [`Provenance::Decoded`] or [`Provenance::HostDelivered`] for delivered bytes whose
/// codings are removed; a body that still carries a coding listed in `Content-Encoding`,
/// reported as [`Provenance::Wire`] or [`Provenance::Unknown`], completes unsuccessfully.
/// Hosts that can distinguish invalid encoded content from an unsupported coding report
/// it through [`Self::execute_with_report`].
///
/// Implementations must report honest client outcome evidence and own
/// cancellation/cleanup. No executor or Send bound is imposed. A closure taking
/// an owned plan can implement this trait and has the same duties. Its arguments
/// carry no report handle, so an unremoved coding receives the implementation remedy.
///
/// [`Provenance::Decoded`]: dynamic_openapi_client::transport::Provenance::Decoded
/// [`Provenance::HostDelivered`]: dynamic_openapi_client::transport::Provenance::HostDelivered
/// [`Provenance::Wire`]: dynamic_openapi_client::transport::Provenance::Wire
/// [`Provenance::Unknown`]: dynamic_openapi_client::transport::Provenance::Unknown
pub trait Transport {
    /// A host future that may borrow its reusable host.
    type Execution<'a>: Future<Output = Outcome>
    where
        Self: 'a;
    /// Execute once; ownership of the plan avoids self-referential futures.
    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Self::Execution<'_>;

    /// Execute once and report any positively identified invalid content coding.
    fn execute_with_report(
        &self,
        request: PreparedRequest,
        cancellation: Cancellation,
        _report: TransportReport,
    ) -> Self::Execution<'_> {
        self.execute(request, cancellation)
    }
}

/// Additional evidence the host can report for a single transport outcome.
#[derive(Clone, Default)]
pub struct TransportReport {
    invalid_content_coding: Arc<AtomicBool>,
    relay: Arc<Mutex<Relay>>,
}

/// An admitted response's media, status, and header section, as the invocation takes them.
type Admitted = (MediaType, u16, Vec<Header>);

/// What a host's response observation and the invocation share for one request of a
/// call that reads records one at a time. Neither side holds the lock across a wait or a wake.
#[derive(Default)]
struct Relay {
    /// Set before the request is sent, for a call whose source is of the 3.2 kind.
    armed: Option<Armed>,
    /// Whether the host has asked [`TransportReport::retain_prefix`].
    asked: bool,
    /// The status of the admitted response, whose offered bytes the invocation reads.
    status: Option<u16>,
    /// The admitted response's media and header section, until the invocation takes them.
    admitted: Option<(MediaType, Vec<Header>)>,
    /// Offered bytes the invocation has not taken yet.
    inbox: Option<Vec<u8>>,
    /// Whether offered bytes await acknowledgement: reading through them, and sending or
    /// suppressing the output of each record they complete.
    owed: bool,
    /// Offered bytes acknowledged, including those of a record still unfinished.
    consumed: usize,
    /// Whether the invocation takes no more bytes.
    stopped: bool,
    invocation: Option<Waker>,
    host: Option<Waker>,
}
/// What decides, from a header section alone, that a response is read record by record.
struct Armed {
    selected: Option<crate::media::Media>,
    files: Vec<u16>,
    head: bool,
    retain: usize,
}

impl TransportReport {
    /// Report that a supported content decoder rejected the complete encoded bytes.
    /// The outcome must preserve the received status, coding headers and wire body
    /// with complete delivery. An unsupported coding, incomplete transfer, cancellation
    /// or configured limit does not establish this reason.
    pub fn invalid_content_coding(&self) {
        self.invalid_content_coding.store(true, Ordering::Relaxed);
    }

    /// Whether the host offers this response's content while receiving it, asked once
    /// after its complete header section and before any content is read. `Some(n)` asks
    /// the host to offer every admitted octet to [`Self::chunk`], with codings removed, and
    /// to retain at most `n` octets as the outcome's diagnostic prefix, reporting them as
    /// stream evidence. `None` leaves the response buffered, as without observation.
    ///
    /// Only a call that reads records one at a time answers `Some`: a [`crate::KIND_32`] call,
    /// or one whose binding sets `responseRecords`. It does so for a 2xx with content in a JSON
    /// sequence media type or in `text/event-stream` that the binding accepts. Each record or
    /// dispatched event, as it completes, is then mapped by the binding's `output` and sent as
    /// an output, unless the mapping leaves it undefined.
    /// `n` is [`crate::Options::diagnostic_content_bytes`], at most `limits.body_bytes`.
    ///
    /// `Some` commits the host to that response: an outcome that then claims no dispatch, no
    /// response or another status fails the call, with no redirect, challenge, refusal or
    /// advice to send again, even when no content was offered and no output sent.
    pub fn retain_prefix(&mut self, status: u16, headers: &[Header]) -> Option<usize> {
        let mut relay = lock(&self.relay);
        let armed = relay.armed.as_ref()?;
        let selected = armed.selected.as_ref();
        let media = response::incremental(status, armed.head, headers, selected, &armed.files);
        let retain = armed.retain;
        if std::mem::replace(&mut relay.asked, true) {
            // One response per report: a second answer could mix two bodies.
            relay.stopped = true;
            return None;
        }
        relay.admitted = Some((media?, headers.to_vec()));
        relay.status = Some(status);
        Some(retain)
    }

    /// Offer admitted content octets, in order, and wait for the invocation to acknowledge
    /// them. Boundaries are arbitrary, and a chunk may end inside a record. `true`
    /// acknowledges the chunk and asks for more: every octet of it has been read, and each
    /// record it completed, including one begun in an earlier chunk, either had its output
    /// committed to the SDK's output queue by [`ProviderOutput::send`], or produced none
    /// because the binding's `output` left it undefined. The octets of a record the chunk
    /// leaves unfinished are held by the invocation and acknowledged with the chunk; that
    /// record's output waits for the octets that finish it, or for the outcome when the
    /// content ends there. So `true` may come with no output at all.
    ///
    /// The acknowledgement is backpressure only as far as the output queue applies it: it
    /// shows that the queue took each output, not that the caller has read any of them, nor
    /// that anything downstream received or processed them. The adapter cannot observe
    /// either.
    ///
    /// `false` asks the host to end the exchange with a failed body, since the invocation will
    /// read no more: a record could not be read or mapped, the chunk was offered before an
    /// earlier one was acknowledged or under another status, or the report was asked about a
    /// second response. Octets of a response [`Self::retain_prefix`] did not admit are
    /// ignored and acknowledged at once. An empty chunk is acknowledged once the call has let go
    /// of its thread. Offer one chunk at a time.
    ///
    /// The invocation keeps polling the host's future while it waits, so a deadline or
    /// failure of the host's own can end the exchange before the chunk is acknowledged: the
    /// host may stop waiting and complete with its outcome. The invocation then reads no
    /// more of the offered octets and does not count them as acknowledged, and no further
    /// record of them produces an output, even one already complete. A send already started
    /// when the host completes is not abandoned: the invocation waits for it before reading
    /// the outcome, so its output, once committed, precedes the terminal, and a failed send
    /// is the terminal instead. Until that send completes, which a full output queue can
    /// delay indefinitely, the invocation does not complete, whatever the host's deadline;
    /// only cancelling or dropping the invocation ends it sooner. A failed exchange is
    /// reported with the response's status. An outcome that reports the content complete
    /// does not match the unacknowledged octets and fails.
    ///
    /// The host's future is polled only when the invocation is polled. The invocation yields
    /// after each record and after each bounded run of octets that completes none, and is
    /// otherwise polled when woken. Nothing is observed between two polls. A caller that
    /// stops polling the invocation stops the host's future too, so a deadline that relies on
    /// being polled takes effect at the next poll, not before.
    pub async fn chunk(&mut self, status: u16, _headers: &[Header], bytes: &[u8]) -> bool {
        let waker = {
            let mut relay = lock(&self.relay);
            if relay.status.is_none() {
                return true;
            }
            if relay.stopped || relay.owed || relay.status != Some(status) {
                relay.stopped = true;
                return false;
            }
            if bytes.is_empty() {
                None
            } else {
                relay.inbox = Some(bytes.to_vec());
                relay.owed = true;
                Some(relay.invocation.take())
            }
        };
        let Some(waker) = waker else {
            // The call never sees it, so a host with nothing but these would keep the thread.
            let mut let_go = false;
            return std::future::poll_fn(|cx| {
                if std::mem::replace(&mut let_go, true) {
                    return Poll::Ready(!lock(&self.relay).stopped);
                }
                cx.waker().wake_by_ref();
                Poll::Pending
            })
            .await;
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        std::future::poll_fn(|cx| {
            let mut relay = lock(&self.relay);
            if relay.stopped {
                Poll::Ready(false)
            } else if !relay.owed {
                Poll::Ready(true)
            } else {
                relay.host = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }

    fn has_invalid_content_coding(&self) -> bool {
        self.invalid_content_coding.load(Ordering::Relaxed)
    }
    fn arm(&self, armed: Armed) {
        lock(&self.relay).armed = Some(armed);
    }
    /// The admission, with its status, and the octets offered since the last call, waking
    /// the invocation when more are offered.
    fn offered(&self, waker: &Waker) -> (Option<Admitted>, Option<Vec<u8>>) {
        let mut relay = lock(&self.relay);
        if !relay
            .invocation
            .as_ref()
            .is_some_and(|w| w.will_wake(waker))
        {
            relay.invocation = Some(waker.clone());
        }
        (admission(&mut relay), relay.inbox.take())
    }
    /// The admission the invocation has not taken yet, for an exchange that completed
    /// before it looked.
    fn admission(&self) -> Option<Admitted> {
        admission(&mut lock(&self.relay))
    }
    /// All `length` offered octets are read, and each record they completed had its output
    /// sent or suppressed: acknowledge them and wake the host.
    fn drained(&self, length: usize) {
        let waker = {
            let mut relay = lock(&self.relay);
            relay.owed = false;
            relay.consumed = relay.consumed.saturating_add(length);
            relay.host.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
    /// The status of the response whose content was admitted to be offered while received.
    fn observed(&self) -> Option<u16> {
        lock(&self.relay).status
    }
    /// Octets acknowledged, and whether any offered octets are not.
    fn delivery(&self) -> (usize, bool) {
        let relay = lock(&self.relay);
        (relay.consumed, relay.owed || relay.inbox.is_some())
    }
    fn stop(&self) {
        let waker = {
            let mut relay = lock(&self.relay);
            relay.stopped = true;
            relay.host.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}
fn admission(relay: &mut Relay) -> Option<Admitted> {
    let status = relay.status?;
    relay
        .admitted
        .take()
        .map(|(media, headers)| (media, status, headers))
}
fn lock(relay: &Mutex<Relay>) -> MutexGuard<'_, Relay> {
    // No code panics while holding it; the state stays consistent either way.
    relay.lock().unwrap_or_else(PoisonError::into_inner)
}
impl<F, Fut> Transport for F
where
    F: Fn(PreparedRequest, Cancellation) -> Fut,
    Fut: Future<Output = Outcome>,
{
    type Execution<'a>
        = Fut
    where
        Self: 'a;
    fn execute(&self, request: PreparedRequest, cancellation: Cancellation) -> Fut {
        self(request, cancellation)
    }
}

type Emit = Pin<Box<dyn Future<Output = Result<(), InvocationError>> + Send>>;
fn emit(mut output: ProviderOutput, value: JsonValue) -> Emit {
    Box::pin(async move { output.send(value).await })
}
/// One of several outputs, which hands the output owner back once [`ProviderOutput::send`]
/// completes: the SDK's output queue took the value, or the send failed. Neither shows that
/// the caller has read it.
type Forward = Pin<Box<dyn Future<Output = (ProviderOutput, Result<(), InvocationError>)> + Send>>;
fn forward(mut output: ProviderOutput, value: JsonValue) -> Forward {
    Box::pin(async move {
        let sent = output.send(value).await;
        (output, sent)
    })
}

/// Octets a sequence reads before it yields, when no record completes among them, in however
/// many pieces they come.
const SCAN: usize = 8192;

/// A response read record by record, or event by event.
struct Sequence {
    records: response::Reader,
    status: u16,
    headers: Vec<Header>,
    /// Offered octets, read from `at`.
    chunk: Vec<u8>,
    at: usize,
    /// Octets read in all, held to `limits.stream_bytes`.
    total: usize,
    /// Octets read since the call last let go of its thread, never more than `SCAN`.
    scanned: usize,
    /// The final response, once received: its content follows, and ends the records.
    received: Option<Received>,
    finished: bool,
    /// For retained content that was cut off, the diagnostic, if any, of the exchange
    /// failure that follows the records or events its received octets ended.
    cut: Option<Option<OpenApiDiagnostic>>,
}
struct Received {
    sent: PreparedRequest,
    outcome: Outcome,
    /// Whether the outcome retains the whole content, none of which was offered.
    whole: bool,
}
impl Sequence {
    fn new(media: &MediaType, kind: Kind, status: u16, headers: Vec<Header>) -> Self {
        Self {
            records: response::Reader::new(media, kind),
            status,
            headers,
            chunk: Vec::new(),
            at: 0,
            total: 0,
            scanned: 0,
            received: None,
            finished: false,
            cut: None,
        }
    }
    fn bytes(&self) -> &[u8] {
        match &self.received {
            Some(Received {
                outcome,
                whole: true,
                ..
            }) => outcome.raw().unwrap_or_default(),
            _ => &self.chunk,
        }
    }
}
/// The next step of a sequence.
enum Advance {
    /// A record's output, to send before reading on.
    Output(JsonValue),
    /// A record the binding's `output` left undefined, or a full scan: yield.
    Yield,
    /// The offered octets are read; the transport offers more or completes.
    Idle,
    /// Every record is read, and each one's output sent or suppressed.
    Ended,
    /// Every record or event that ended before content was cut off is read, and each one's
    /// output sent or suppressed: the exchange failure follows.
    Cut,
    Failed(response::Unread),
}

/// What a 2xx's value becomes under the binding's `output`: its expression's value, its
/// member map's object, or the value itself. `event` says that the value is an event.
fn output(
    plan: &Plan,
    work: &CancellationToken,
    status: u16,
    headers: &[Header],
    value: Option<JsonValue>,
    event: bool,
) -> Result<Option<JsonValue>, response::Unread> {
    if let Some(text) = &plan.output_expression {
        let read = value.as_ref();
        return expression::response(("/output", text), read, event, status, headers, work);
    }
    match &plan.output {
        Some(output) => output.shape(headers, value).map(Some),
        None => Ok(value),
    }
}

/// The unsuccessful completion of a final non-2xx that the binding's `failure` does not map.
pub(crate) fn unmapped() -> InvocationError {
    InvocationError::new(crate::CODE_STATUS, None).expect("a nonempty code")
}
/// The unsuccessful completion of a final response that cannot become a value.
pub(crate) fn unreadable() -> InvocationError {
    InvocationError::new(crate::CODE_RESPONSE, None).expect("a nonempty code")
}

/// The content a request is sent with.
enum Sent {
    /// JSON text, sent with its numbers exact.
    Json(Value),
    /// The octets the caller supplied.
    Octets(Vec<u8>),
    /// Any other octets the content table gives, which take a supplied content coding.
    Written(Vec<u8>),
    /// `multipart/form-data` fields, which the client frames.
    Multipart(Vec<crate::form::Field>),
    /// A form's named members, and the parts of those whose nested content needs its own.
    Fields(Vec<(String, Value)>, crate::form::lists::Nested),
    /// Multipart content given as an array of parts.
    List(crate::form::lists::List),
}

/// What the final response is read against, once the request is prepared.
struct Plan {
    prepared: Arc<analysis::Prepared>,
    unit: usize,
    /// The binding's `failure` response keys.
    failure: Vec<crate::binding::Selector>,
    response_media: Option<crate::media::Media>,
    /// The binding's `responseRecords`.
    response_records: bool,
    /// The success statuses for which Swagger 2.0 declares a file, which stays one value
    /// under `responseRecords` (OA20-042). Empty without that member.
    files: Vec<u16>,
    /// The binding's output member map, which shapes a complete final 2xx.
    output: Option<response::Output>,
    /// The binding's `output` and `failure`, where each is an expression.
    output_expression: Option<String>,
    failure_expression: Option<String>,
    /// What a final 401 to the first request asks for, when the target has a usable
    /// alternative that needs credentials at the destination.
    reauthentication: Option<Reauthentication>,
    /// The request with the kind's own `Accept` where a supplied Swagger 2.0 `Accept`
    /// parameter replaced it. It follows each redirect beside the request sent, and is sent
    /// instead once a redirect left the destination's origin, since a header parameter then
    /// goes no further (OA20-032).
    generated_accept: Option<PreparedRequest>,
}
impl Plan {
    /// The request that follows a redirect: `next`, or once the destination's origin is
    /// `left`, the one with the kind's own `Accept`.
    fn follow(&mut self, next: PreparedRequest, outcome: &Outcome, left: bool) -> PreparedRequest {
        let generated = self.generated_accept.take();
        let Some(Ok(Some(generated))) = generated.map(|request| request.follow_redirect(outcome))
        else {
            return next;
        };
        if left {
            return generated;
        }
        self.generated_accept = Some(generated);
        next
    }
    fn maps(&self, status: u16) -> bool {
        self.failure.iter().any(|key| key.matches(status))
    }
    /// Whether a 2xx JSON sequence or event stream is read record by record, and each
    /// record's output sent as it completes: always under OpenAPI 3.2 (OA32-034, OA32-039),
    /// and where the binding asks for it under the earlier kinds (OA31-137, OA20-014).
    fn incremental(&self) -> bool {
        self.prepared.kind == Kind::OpenApi32 || self.response_records
    }
}
/// Enough to write a first-request 401's challenge, which is built only when one arrives.
struct Reauthentication {
    alternatives: Vec<usize>,
    fields: security::SuppliedFields,
    destination: Destination,
    /// The server fields the attempt applied, as JSON text.
    server: Option<String>,
}

/// Provider job preserving conditional Send: a local host stays local; a Sync
/// host with Send execution futures can be used by native multithreaded callers.
/// Dropping it cancels its client token and drops pending host work.
pub struct InvocationFuture<'a, T: Transport> {
    provider: &'a OpenApi<T>,
    request: BindingRequest,
    /// Whether the kind and the binding's data passed the checks made before any input is
    /// read.
    admitted: bool,
    input: Option<ProviderInput>,
    value: Option<JsonValue>,
    output: Option<ProviderOutput>,
    execution: Option<Pin<Box<T::Execution<'a>>>>,
    transport_report: TransportReport,
    /// The request the pending execution sends; the redirect step derives the next
    /// request from it and its outcome.
    sent: Option<PreparedRequest>,
    plan: Option<Plan>,
    /// Redirects followed so far.
    hops: usize,
    /// Whether any followed redirect left the destination origin (OA31-115).
    left_origin: bool,
    /// The response that asks the next hop to resend its body to another origin.
    previous_redirect: Option<response::ResponseDiagnostics>,
    /// Whether sending the invocation again could repeat an unsafe request.
    unsafe_dispatched: bool,
    /// Number of credential schemes applied to the initial request.
    initial_credentials: usize,
    emitting: Option<Emit>,
    /// A response being read one record at a time, and the send of one record's output
    /// while it is in flight.
    sequence: Option<Sequence>,
    forwarding: Option<Forward>,
    /// Why an observed sequence stopped, reported with the outcome that follows.
    late: Option<(u16, response::Unread)>,
    /// The outcome of an observed exchange the host ended before the octets it offered were
    /// acknowledged. Read once the send in flight, if any, completes, instead of any further
    /// record; if that send fails, its error ends the invocation and this is not read.
    ended: Option<Outcome>,
    control: openbindings_invocation::Cancellation,
    cancellation: Cancellation,
    work: CancellationToken,
    /// Whether the request sent is a HEAD request, whose response carries no content.
    head: bool,
    /// Whether the request sent has a safe method (RFC 9110 section 9.2.1).
    safe: bool,
    done: bool,
}
impl<T: Transport> InvocationFuture<'_, T> {
    /// Enter the transport with `request`, a separate call per hop, keeping the request
    /// for the redirect step, which needs the request that produced each outcome.
    fn send(&mut self, request: PreparedRequest) {
        if self.hops == 0 {
            self.initial_credentials = request.credential_schemes().len();
        }
        self.head = matches!(request.method(), Method::Head);
        self.safe = matches!(
            request.method(),
            Method::Get | Method::Head | Method::Options | Method::Trace | Method::Query
        );
        self.sent = Some(request.clone());
        self.transport_report = TransportReport::default();
        if let Some(plan) = self.plan.as_ref().filter(|plan| plan.incremental()) {
            self.transport_report.arm(Armed {
                selected: plan.response_media.clone(),
                files: plan.files.clone(),
                head: self.head,
                // More would be past what the client keeps of a response, and count as cut off.
                retain: (self.provider.options.diagnostic_content_bytes)
                    .min(self.provider.options.limits.body_bytes),
            });
        }
        self.execution = Some(Box::pin(self.provider.transport.execute_with_report(
            request,
            self.cancellation.clone(),
            self.transport_report.clone(),
        )));
    }
    fn report(&self, diagnostic: OpenApiDiagnostic) {
        self.output
            .as_ref()
            .expect("output before emission")
            .report_diagnostic(Arc::new(diagnostic));
    }

    fn stop(&self, stop: Stop) -> InvocationError {
        match stop {
            Stop::Refused(reason) => {
                self.report(reason.into());
                InvocationError::refused()
            }
            Stop::Ended(error) => error,
        }
    }

    /// The next step after a service answers with other media than the binding's.
    fn media_mismatch(
        &self,
        plan: &Plan,
        status: u16,
        selected: &crate::media::Media,
        received: &[u8],
    ) -> (response::ResponseReason, Message, Remedy) {
        let unit = &plan.prepared.units[plan.unit];
        let profile = unit.profile.as_ref().expect("prepared request's profile");
        match response::accepting(selected, received, &profile.responses, status) {
            Some(media) => (
                response::ResponseReason::ResponseMediaMismatch,
                message!(
                    "To accept this response, set responseMedia to {:?}",
                    media.canonical()
                ),
                Remedy::binding_data("/responseMedia").stated(),
            ),
            None => (
                response::ResponseReason::ResponseMediaUndeclared,
                "The description does not declare this media type for this status (OA31-105)"
                    .into(),
                Remedy::description(format!("{}/responses", unit.source_ref)),
            ),
        }
    }

    /// Report why a final response of `status` cannot become outputs, and its terminal.
    fn fail(
        &self,
        unread: response::Unread,
        status: u16,
        sent: &PreparedRequest,
        outcome: &Outcome,
    ) -> InvocationError {
        let (error, why) = unread.completion(status, None);
        if let Some(mut why) = why {
            why.response = response::ResponseDiagnostics::of(
                sent,
                outcome,
                self.head,
                self.provider.options.diagnostic_content_bytes,
            );
            self.report(why);
        }
        error
    }

    /// Take what the transport offered of a response read by records since the last
    /// poll, its admission and then its octets. Whether there is anything new to read.
    fn offered(&mut self, cx: &Context<'_>) -> bool {
        let Some(plan) = self.plan.as_ref().filter(|plan| plan.incremental()) else {
            return false;
        };
        let kind = plan.prepared.kind;
        let (admitted, chunk) = self.transport_report.offered(cx.waker());
        if self.late.is_some() {
            return false;
        }
        let mut new = false;
        if let Some((media, status, headers)) = admitted {
            self.sequence = Some(Sequence::new(&media, kind, status, headers));
            new = true;
        }
        if let Some(chunk) = chunk
            && let Some(sequence) = &mut self.sequence
        {
            sequence.chunk = chunk;
            sequence.at = 0;
            new = true;
        }
        new
    }
    /// Read the sequence up to its next record and apply the binding's `output` to it,
    /// once for each record and never at its end.
    fn advance(&mut self) -> Advance {
        let limits = &self.provider.options.limits;
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        let Some(sequence) = self.sequence.as_mut() else {
            return Advance::Idle;
        };
        let record = loop {
            if let Some(&byte) = sequence.bytes().get(sequence.at) {
                if sequence.scanned == SCAN {
                    sequence.scanned = 0;
                    return Advance::Yield;
                }
                // The largest count is no total, also where 32 bits hold it.
                if sequence.total == limits.stream_bytes && limits.stream_bytes != usize::MAX {
                    let (name, bound) = ("limits.stream_bytes", limits.stream_bytes);
                    break Err(response::Unread::Bound(name, bound));
                }
                sequence.at += 1;
                sequence.total = sequence.total.saturating_add(1);
                sequence.scanned += 1;
                match sequence.records.push(byte, limits) {
                    Ok(None) => continue,
                    Ok(Some(record)) => break Ok(record),
                    Err(unread) => break Err(unread.of_item()),
                }
            }
            if sequence.received.is_none() {
                // Every offered octet is read, and each record they completed was sent or
                // suppressed; an unfinished record's octets stay with the parser. Acknowledge
                // the chunk: the host may offer more.
                if !sequence.chunk.is_empty() {
                    self.transport_report.drained(sequence.chunk.len());
                    sequence.chunk = Vec::new();
                    sequence.at = 0;
                }
                return Advance::Idle;
            }
            // Only complete content ends a last record: one it was cut off in has no value,
            // even when its octets are JSON, and an event it was cut off in is not dispatched.
            if sequence.cut.is_some() {
                return Advance::Cut;
            }
            if std::mem::replace(&mut sequence.finished, true) {
                return Advance::Ended;
            }
            match sequence.records.finish(limits) {
                Ok(Some(record)) => break Ok(record),
                Ok(None) => return Advance::Ended,
                Err(unread) => break Err(unread.of_item()),
            }
        };
        let (status, headers) = (sequence.status, &sequence.headers);
        let event = matches!(sequence.records, response::Reader::Events(_));
        let mapped = record
            .and_then(|record| output(plan, &self.work, status, headers, Some(record), event));
        match mapped {
            Ok(Some(value)) => Advance::Output(value),
            Ok(None) => Advance::Yield,
            Err(unread) => Advance::Failed(unread),
        }
    }

    /// The terminal of a sequence that stopped, or `None` while an observed one waits for
    /// the host to end the exchange it will read no more of.
    fn fail_late(&mut self, unread: response::Unread) -> Option<InvocationError> {
        let Some(sequence) = self.sequence.take() else {
            return Some(InvocationError::execution_failed());
        };
        match &sequence.received {
            Some(received) => {
                Some(self.fail(unread, sequence.status, &received.sent, &received.outcome))
            }
            None => {
                self.late = Some((sequence.status, unread));
                self.transport_report.stop();
                None
            }
        }
    }

    /// Poll the host's future while octets it offered are unacknowledged, which it waits on
    /// in [`TransportReport::chunk`], so that a deadline or failure the host keeps can end
    /// the exchange without waiting for every record's output to be sent. Its outcome waits
    /// in `ended`, behind any send already in flight.
    fn watch(&mut self, cx: &mut Context<'_>) {
        let reading = self
            .sequence
            .as_ref()
            .is_some_and(|sequence| sequence.received.is_none() && !sequence.chunk.is_empty());
        if !reading {
            return;
        }
        if let Some(execution) = &mut self.execution
            && let Poll::Ready(outcome) = execution.as_mut().poll(cx)
        {
            self.execution = None;
            self.ended = Some(outcome);
        }
    }

    /// Where the call reads records one at a time, read a final 2xx in a JSON sequence media type record by
    /// record, or in `text/event-stream` event by event: after the octets the host offered
    /// while receiving it, or from the content the outcome retains when it offered none.
    /// `None` reads the response whole, as every other response is read.
    fn incremental(
        &mut self,
        sent: &PreparedRequest,
        outcome: &Outcome,
        status: u16,
    ) -> Option<Result<(), response::Unread>> {
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        if !plan.incremental() {
            return None;
        }
        let kind = plan.prepared.kind;
        let observed = self.sequence.take().or_else(|| {
            let (media, status, headers) = self.transport_report.admission()?;
            Some(Sequence::new(&media, kind, status, headers))
        });
        let (consumed, owed) = self.transport_report.delivery();
        let headers = outcome.headers().unwrap_or_default();
        let selected = plan.response_media.as_ref();
        let media = response::incremental(status, self.head, headers, selected, &plan.files);
        let invalid = self.transport_report.has_invalid_content_coding();
        let received = |whole| Received {
            sent: sent.clone(),
            outcome: outcome.clone(),
            whole,
        };
        let sequence = match (media, outcome.streamed_bytes(), observed) {
            (None, _, None) if consumed == 0 && !owed => return None,
            (Some(_), Some(offered), Some(mut sequence))
                if offered == consumed
                    && !owed
                    && sequence.status == status
                    && sequence.headers == headers =>
            {
                // Every offered octet was acknowledged; the outcome must still show their
                // codings removed.
                if let Err(unread) = response::decoded(headers, outcome.provenance(), invalid) {
                    return Some(Err(unread));
                }
                sequence.received = Some(received(false));
                sequence
            }
            (Some(media), None, _) if consumed == 0 && !owed => {
                if let Err(unread) = response::representation(outcome, self.head, invalid) {
                    return Some(Err(unread));
                }
                let mut sequence = Sequence::new(&media, kind, status, headers.to_vec());
                sequence.received = Some(received(true));
                sequence
            }
            _ => return Some(Err(self.mismatch(sent, outcome).into())),
        };
        self.sequence = Some(sequence);
        Some(Ok(()))
    }

    /// Whether `outcome` contradicts the response the host admitted through
    /// [`TransportReport::retain_prefix`]: the outcome claims that nothing was sent, no
    /// response, or another status. Admission follows a 2xx's complete header section, so it
    /// shows the request was sent and answered whether or not any content was offered, read
    /// or mapped to an output: no redirect, challenge, refusal or advice to send again may
    /// follow from the outcome.
    fn contradicts(&self, outcome: &Outcome) -> bool {
        let Some(status) = self.transport_report.observed() else {
            return false;
        };
        outcome.dispatch() == DispatchEvidence::NotDispatched || outcome.status() != Some(status)
    }

    /// Report an outcome that does not match the response content the host offered while
    /// receiving it, with the response it claims, and the terminal that ends the call.
    fn mismatch(&self, sent: &PreparedRequest, outcome: &Outcome) -> InvocationError {
        let mut why = OpenApiDiagnostic::failure(
            "The transport's outcome does not match the response content it offered while receiving it.".into(),
            Remedy::implementation("response observation"),
        );
        why.response = response::ResponseDiagnostics::of(
            sent,
            outcome,
            self.head,
            self.provider.options.diagnostic_content_bytes,
        );
        self.report(why);
        InvocationError::execution_failed()
    }

    /// Where the call reads records one at a time, those of a final 2xx sequence whose exchange
    /// failed after its complete header section, from the content the outcome retains when
    /// the host offered none: those its received octets ended, as a host offering them while
    /// receiving them delivers, before the failure ends the call. `None` for anything else,
    /// which fails at once.
    fn cut_sequence(&self, sent: &PreparedRequest, outcome: &Outcome) -> Option<Sequence> {
        let plan = self.plan.as_ref()?;
        if !plan.incremental()
            || self.sequence.is_some()
            || self.transport_report.observed().is_some()
            || self.transport_report.delivery() != (0, false)
            || outcome.streamed_bytes().is_some()
            || outcome.dispatch() != DispatchEvidence::Dispatched
            || outcome.raw().is_none()
        {
            return None;
        }
        let status = response::complete(outcome).ok()?;
        let headers = outcome.headers()?;
        let selected = plan.response_media.as_ref();
        let media = response::incremental(status, self.head, headers, selected, &plan.files)?;
        let invalid = self.transport_report.has_invalid_content_coding();
        response::decoded(headers, outcome.provenance(), invalid).ok()?;
        let kind = plan.prepared.kind;
        let mut sequence = Sequence::new(&media, kind, status, headers.to_vec());
        sequence.received = Some(Received {
            sent: sent.clone(),
            outcome: outcome.clone(),
            whole: true,
        });
        Some(sequence)
    }

    /// Where the call reads records one at a time, the status of a final 2xx whose exchange
    /// failed after its complete header section, and why its media is not the one the binding's
    /// `responseMedia` names, which decides the outcome ahead of the failure
    /// (OA31-117, OA32-034).
    fn cut_mismatch(&self, outcome: &Outcome) -> Option<(u16, response::Unread)> {
        let plan = self.plan.as_ref().filter(|plan| plan.incremental())?;
        if self.sequence.is_some() || outcome.dispatch() != DispatchEvidence::Dispatched {
            return None;
        }
        let status = response::complete(outcome).ok()?;
        let octets = outcome.raw().is_some_and(|raw| !raw.is_empty());
        let unread = response::sequence_mismatch(
            plan.response_records.then_some(octets),
            status,
            self.head,
            outcome.headers()?,
            plan.response_media.as_ref()?,
            &self.provider.options.limits,
            |selected, received| self.media_mismatch(plan, status, selected, received),
        )?;
        Some((status, unread))
    }

    /// The credentials a 401 asks for: it answers the invocation's only transmission, and the
    /// destination can use some there. Only transmission means no redirect followed, and either
    /// a safe method, which requested no effect whatever a host resent, or a host that declared
    /// it resends nothing: a host that manages its own resending may have sent the request twice.
    fn asks_again(&self, outcome: &Outcome, status: u16) -> Option<&Reauthentication> {
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        plan.reauthentication.as_ref().filter(|_| {
            status == 401
                && self.hops == 0
                && (self.safe
                    || outcome.replay_assurance() == Some(ReplayAssurance::NoReplayDeclared))
        })
    }

    /// Whether the content of the final response `outcome` decides how the call ends: a 2xx's,
    /// and that of a status the binding's `failure` applies to (OA31-117).
    fn reads(&self, outcome: &Outcome) -> bool {
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        outcome.status().is_some_and(|status| {
            (200..300).contains(&status)
                || status != 407
                    && self.asks_again(outcome, status).is_none()
                    && (plan.maps(status) || plan.failure_expression.is_some())
        })
    }

    /// The outcome of a final response of `status` that is complete, or whose content is not
    /// read ([`Self::reads`]).
    fn conclude(
        &self,
        sent: &PreparedRequest,
        outcome: &Outcome,
        status: u16,
    ) -> Result<Option<JsonValue>, response::Unread> {
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        let options = &self.provider.options;
        let reading = || {
            let kind = plan.prepared.kind;
            let declared = declared(&plan.prepared, sent, status, &self.cancellation)?;
            Ok::<_, InvocationError>(response::Reading { kind, declared })
        };
        let content = || {
            response::content(
                outcome,
                reading()?,
                self.head,
                plan.response_media.as_ref(),
                &options.limits,
                self.transport_report.has_invalid_content_coding(),
                |selected, received| self.media_mismatch(plan, status, selected, received),
            )
        };
        let evaluate = |at, text: &str, body: Option<&JsonValue>| {
            let headers = outcome
                .headers()
                .ok_or_else(InvocationError::execution_failed)?;
            expression::response((at, text), body, false, status, headers, &self.work)
        };
        if (200..300).contains(&status) {
            let value = content()?;
            let headers = outcome
                .headers()
                .ok_or_else(InvocationError::execution_failed)?;
            return output(plan, &self.work, status, headers, value, false);
        }
        // Such a 401 never reaches `failure`.
        if let Some(again) = self.asks_again(outcome, status) {
            let unit = &plan.prepared.units[plan.unit];
            let profile = unit
                .profile
                .as_ref()
                .map_err(|_| InvocationError::execution_failed())?;
            let challenge = security::rejected(
                profile,
                &again.alternatives,
                &again.fields,
                &again.destination,
                again.server.as_deref(),
                options,
                &self.work,
            );
            // A request was sent, so a challenge that cannot be written within the budget
            // is no refusal: it ends the exchange unsuccessfully.
            return Err(if challenge.code() == "ERR_REFUSED" {
                response::Unread::ChallengeLimit
            } else {
                challenge.into()
            });
        }
        // A 407 comes from a proxy, not the API, and is never mapped.
        if status == 407 {
            return Err(response::Unread::ProxyStatus);
        }
        if plan.maps(status) {
            return content();
        }
        if let Some(text) = &plan.failure_expression {
            // Content that cannot be read is undefined here, and the expression can still
            // map the status.
            let body = match content() {
                Err(unread) if unread.is_unreadable() => None,
                content => content?,
            };
            if let Some(value) = evaluate("/failure", text, body.as_ref())? {
                return Ok(Some(value));
            }
        }
        if status == 401
            && self.hops != 0
            && sent.credential_schemes().len() < self.initial_credentials
        {
            // On the same origin only query credentials can disappear. Across
            // origins the redirect rules prevent sending any credential.
            let (detail, target) = if self.left_origin {
                (
                    "Credentials are not sent after a redirect to another origin (OA31-115). Use a binding for the redirect's destination.",
                    "the redirect across origins",
                )
            } else {
                (
                    "Query credentials are not sent again after a redirect (OA31-115). Use a binding for the redirect's destination.",
                    "the redirect that dropped the query credential",
                )
            };
            return Err(response::Unread::Status(
                detail.into(),
                Remedy::service(target).stated(),
            ));
        }
        let unit = &plan.prepared.units[plan.unit];
        if status == 401 && self.hops != 0 && lost_fixed_key(&unit.operation, sent.target()) {
            return Err(response::Unread::Status(
                "The redirect left out the API key written in the binding's path, and a redirect does not add it again (OA31-115). Use a binding for the redirect's destination.".into(),
                Remedy::service("the redirect that dropped the API key").stated(),
            ));
        }
        let profile = unit.profile.as_ref().ok();
        Err(response::status_guidance(
            outcome, status, self.head, sent, profile,
        ))
    }
}
impl<T: Transport> Unpin for InvocationFuture<'_, T> {}

/// What Swagger 2.0 declares of how the response of `status` to `sent` is read.
fn declared(
    p: &analysis::Prepared,
    sent: &PreparedRequest,
    status: u16,
    cancellation: &Cancellation,
) -> Result<response::Declared, InvocationError> {
    let native = p.kind == Kind::Swagger20;
    match sent.response_declaration(status).filter(|_| native) {
        Some((_, response)) => response::Declared::of(&p.document, &response, cancellation)
            .map_err(|_| InvocationError::execution_failed()),
        None => Ok(response::Declared::Other),
    }
}

/// Whether a redirect's `target` lacks an API key that a literal pair of the Paths key writes.
/// The description publishes that key, so the client lists it as no credential of the call.
fn lost_fixed_key(operation: &dynamic_openapi_client::Operation, target: &str) -> bool {
    let (Ok(target), Ok(parameters)) = (url::Url::parse(target), operation.parameters()) else {
        return false;
    };
    parameters.iter().any(|p| {
        p.supplied_by_key()
            && !p.api_keys.is_empty()
            && !target.query_pairs().any(|(name, _)| name == p.name())
    })
}
impl<T: Transport> Drop for InvocationFuture<'_, T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.transport_report.stop();
    }
}
impl<T: Transport> Future for InvocationFuture<'_, T> {
    type Output = Result<(), InvocationError>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(!this.done, "polled completed adapter job");
        let mut closed_input = false;
        let result = loop {
            if Pin::new(&mut this.control).poll(cx).is_ready() {
                this.cancellation.cancel();
                break Poll::Ready(Err(InvocationError::cancelled()));
            }
            // An unknown kind or unusable binding data refuses before any input is read.
            if !this.admitted {
                if let Err(stop) = admit(&this.request, &this.work) {
                    this.input = None;
                    break Poll::Ready(Err(this.stop(stop)));
                }
                this.admitted = true;
            }
            if let Some(input) = &mut this.input {
                let value = match Pin::new(input).poll_next(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(value) => value,
                };
                if let Some(value) = value {
                    if this.value.is_some() {
                        this.input = None;
                        break Poll::Ready(Err(this.stop(refused_because(
                            "second-input",
                            "The call received a second input value. Supply at most one value (OA31-037).".into(),

                            Remedy::input("").stated(),
))));
                    }
                    this.value = Some(value);
                    continue;
                }
                this.input = None;
                // One request from the first value, or from no value when input closed first.
                let value = this.value.take();
                let (prepared, plan) = match prepare_request(
                    this.provider,
                    &this.request,
                    value.as_ref(),
                    &this.work,
                    &this.cancellation,
                ) {
                    Ok(prepared) => prepared,
                    Err(stop) => break Poll::Ready(Err(this.stop(stop))),
                };
                if this.work.is_cancelled() {
                    break Poll::Ready(Err(InvocationError::cancelled()));
                }
                this.plan = Some(plan);
                this.send(prepared);
                closed_input = true;
            }
            this.watch(cx);
            if let Some(forwarding) = &mut this.forwarding {
                let (output, sent) = match forwarding.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(forwarded) => forwarded,
                };
                this.forwarding = None;
                this.output = Some(output);
                if let Err(error) = sent {
                    this.transport_report.stop();
                    break Poll::Ready(Err(error));
                }
                // Yield after each record, as after one the binding's `output` suppresses,
                // unless the exchange already ended.
                if this.ended.is_none() {
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
            }
            // The SDK reports the closed input before a record committed in the same poll.
            // The caller's next read would poll this call again with that record still
            // queued, and keep it one record ahead of the caller. Let the report go first.
            if closed_input && this.sequence.is_some() {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            // Once the host ended the exchange, no further record is read.
            if this.sequence.is_some() && this.ended.is_none() {
                match this.advance() {
                    Advance::Output(value) => {
                        let output = this.output.take().expect("one output owner");
                        this.forwarding = Some(forward(output, value));
                        continue;
                    }
                    Advance::Yield => {
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                    Advance::Ended => break Poll::Ready(Ok(())),
                    Advance::Cut => {
                        if let Some(why) = this.sequence.take().and_then(|s| s.cut).flatten() {
                            this.report(why);
                        }
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                    Advance::Failed(unread) => {
                        if let Some(error) = this.fail_late(unread) {
                            break Poll::Ready(Err(error));
                        }
                    }
                    Advance::Idle => {}
                }
            }
            if this.execution.is_some() || this.ended.is_some() {
                let outcome = if let Some(outcome) = this.ended.take() {
                    outcome
                } else {
                    let execution = this.execution.as_mut().expect("a pending execution");
                    match execution.as_mut().poll(cx) {
                        Poll::Pending if this.offered(cx) => continue,
                        Poll::Pending => {
                            if let Some(sequence) = &mut this.sequence {
                                sequence.scanned = 0;
                            }
                            return Poll::Pending;
                        }
                        Poll::Ready(outcome) => outcome,
                    }
                };
                this.execution = None;
                let sent = this
                    .sent
                    .take()
                    .expect("the request that produced the outcome");
                // The caller's cancellation ended the call above. A host that cancelled the
                // exchange itself may already hold the complete response: the call can end
                // on it, but sends nothing more.
                let cancelled = outcome.cancelled();
                if cancelled
                    && (outcome.error().is_some()
                        || outcome.body_state() != Some(BodyState::Complete))
                {
                    break Poll::Ready(Err(InvocationError::cancelled()));
                }
                // An observed sequence that stopped ends with its own reason, whatever
                // the host made of the exchange it asked to end.
                if let Some((status, unread)) = this.late.take() {
                    break Poll::Ready(Err(this.fail(unread, status, &sent, &outcome)));
                }
                // An admitted response, with or without content taken, outranks an outcome
                // that contradicts it: nothing is sent again, no credentials are asked for and
                // nothing is refused on that outcome's word.
                if this.contradicts(&outcome) {
                    break Poll::Ready(Err(this.mismatch(&sent, &outcome)));
                }
                // A request the host or the client's admission shows was never dispatched was
                // not sent: before the first request is sent the invocation is refused; after
                // a redirect, the exchange fails.
                if outcome.dispatch() == DispatchEvidence::NotDispatched {
                    let first = this.hops == 0;
                    let previous_redirect = this.previous_redirect.take();
                    this.report(OpenApiDiagnostic::not_dispatched(
                        &outcome,
                        first,
                        previous_redirect,
                    ));
                    break Poll::Ready(Err(if first {
                        InvocationError::refused()
                    } else {
                        InvocationError::execution_failed()
                    }));
                }
                this.unsafe_dispatched |= !this.safe;
                let head = this.head;
                let diagnostic_content_bytes = this.provider.options.diagnostic_content_bytes;
                let facts = || {
                    response::ResponseDiagnostics::of(
                        &sent,
                        &outcome,
                        head,
                        diagnostic_content_bytes,
                    )
                };
                let step = match redirect::step(&sent, &outcome, &mut this.left_origin) {
                    // A bound cut off content that the outcome depends on (OA31-117).
                    Err(redirect::End::Final | redirect::End::Stopped { .. })
                        if response::past_bound(&outcome) && this.reads(&outcome) =>
                    {
                        Err(redirect::End::Failed(None))
                    }
                    step => step,
                };
                let redirect_stop = match step {
                    Ok(next) => {
                        // Cancellation is checked between hops, before the transport is
                        // entered again.
                        if cancelled || this.work.is_cancelled() {
                            break Poll::Ready(Err(InvocationError::cancelled()));
                        }
                        let plan = this.plan.as_mut().expect("a prepared request's plan");
                        let next = plan.follow(next, &outcome, this.left_origin);
                        this.hops += 1;
                        this.previous_redirect = response::ResponseDiagnostics::of(
                            &sent, &outcome, this.head, 0,
                        )
                        .map(|mut response| {
                            response.redirect_origin = url::Url::parse(next.target())
                                .ok()
                                .map(|to| to.origin().ascii_serialization());
                            response
                        });
                        this.send(next);
                        continue;
                    }
                    Err(redirect::End::Final) => None,
                    Err(redirect::End::Stopped {
                        origin,
                        reason,
                        remedy,
                        cause,
                    }) => Some((origin, reason, remedy, cause)),
                    Err(redirect::End::Limit(maximum, cause)) => {
                        let reason = if maximum == redirect::MAX {
                            message!(
                                "The response would take more than {} redirects (OA31-113). This adapter sets the host limit at {}. Ask the service to shorten the redirect chain.",
                                maximum,
                                redirect::MAX
                            )
                        } else {
                            message!(
                                "The response would take more than {} redirects. The host can raise limits.redirects up to {}.",
                                maximum,
                                redirect::MAX
                            )
                        };
                        let mut why = OpenApiDiagnostic::failure(
                            reason,
                            Remedy::implementation_limit("limits.redirects").stated(),
                        );
                        why.limit = Some("limits.redirects");
                        why.cause = Some(Box::new(cause));
                        why.response = facts();
                        this.report(why);
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                    Err(redirect::End::Failed(cause)) => {
                        if let Some((status, unread)) = this.cut_mismatch(&outcome) {
                            break Poll::Ready(Err(this.fail(unread, status, &sent, &outcome)));
                        }
                        let mut why = OpenApiDiagnostic::exchange(
                            &outcome,
                            cause,
                            this.hops == 0,
                            !this.unsafe_dispatched,
                        );
                        // A retained sequence that was cut off first delivers the records or
                        // events its received octets ended, as an observing host's does.
                        let cut = this.cut_sequence(&sent, &outcome);
                        // Outputs of a sequence may already be queued under this response, or
                        // will be: its status stays with the failure that ends it.
                        if let Some(why) = &mut why
                            && (this.sequence.is_some() || cut.is_some())
                        {
                            why.response = facts();
                        }
                        if let Some(mut sequence) = cut {
                            sequence.cut = Some(why);
                            this.sequence = Some(sequence);
                            continue;
                        }
                        if let Some(why) = why {
                            this.report(why);
                        }
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                };
                let status = match response::complete(&outcome) {
                    Ok(status) => status,
                    Err((reason, remedy)) => {
                        let mut diagnostic = OpenApiDiagnostic::failure(reason.into(), remedy);
                        diagnostic.response = facts();
                        this.report(diagnostic);
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                };
                let concluded = match this.incremental(&sent, &outcome, status) {
                    Some(Ok(())) => continue,
                    Some(Err(unread)) => Err(unread),
                    None => this.conclude(&sent, &outcome, status),
                };
                match concluded {
                    Ok(Some(value)) => {
                        this.emitting =
                            Some(emit(this.output.take().expect("one output owner"), value));
                    }
                    Ok(None) => break Poll::Ready(Ok(())),
                    Err(unread) => {
                        let action = redirect_stop
                            .as_ref()
                            .map(|(_, reason, remedy, _)| (reason, remedy.clone()));
                        let (error, why) = unread.completion(status, action);
                        // The answer to a context challenge would be another request.
                        if cancelled && error.context_required().is_some() {
                            break Poll::Ready(Err(InvocationError::cancelled()));
                        }
                        if let Some(mut why) = why {
                            let mut response = facts();
                            if let Some((origin, _, _, cause)) = redirect_stop {
                                why.cause = cause;
                                if let Some(response) = &mut response {
                                    response.redirect_origin = origin;
                                }
                            }
                            why.response = response;
                            this.report(why);
                        }
                        break Poll::Ready(Err(error));
                    }
                }
            }
            if let Some(emitting) = &mut this.emitting {
                break emitting.as_mut().poll(cx);
            }
        };
        if result.is_ready() {
            this.done = true;
        }
        result
    }
}
impl<T: Transport> BindingInvoker for OpenApi<T> {
    type Invoke<'a>
        = InvocationFuture<'a, T>
    where
        Self: 'a;
    type Preflight<'a>
        = Ready<Result<Option<ContextChallenge>, InvocationError>>
    where
        Self: 'a;
    fn handle_invoke<'a>(
        &'a self,
        request: BindingRequest,
        io: ProviderIo,
        work: CancellationToken,
    ) -> Self::Invoke<'a> {
        let (input, output) = io.split();
        InvocationFuture {
            provider: self,
            admitted: false,
            request,
            input: Some(input),
            value: None,
            output: Some(output),
            execution: None,
            transport_report: TransportReport::default(),
            sent: None,
            plan: None,
            hops: 0,
            left_origin: false,
            previous_redirect: None,
            unsafe_dispatched: false,
            initial_credentials: 0,
            emitting: None,
            sequence: None,
            forwarding: None,
            late: None,
            ended: None,
            control: work.cancelled(),
            cancellation: Cancellation::default(),
            work,
            head: false,
            safe: false,
            done: false,
        }
    }
    /// Predict from the binding and the context alone, without input: the server or
    /// credential challenge a call would complete with, `None` when it needs neither, or
    /// `ERR_REFUSED` when every call of the binding with this context is refused, whatever
    /// its input. A call may still refuse its input first.
    fn handle_preflight<'a>(
        &'a self,
        request: BindingRequest,
        control: CancellationToken,
    ) -> Self::Preflight<'a> {
        ready(match self.preflight_details(&request, &control) {
            Ok(Preflight::Ready) => Ok(None),
            Ok(Preflight::Challenge(challenge)) => Ok(Some(challenge)),
            Ok(Preflight::Refused(_)) => Err(InvocationError::refused()),
            Err(error) => Err(error),
        })
    }
}
impl<T: Slot> CanActOnKind for OpenApi<T> {
    /// True exactly for the two kinds, and only once a transport is bound.
    fn can_act_on(&self, kind: &str) -> bool {
        T::INVOKES && Kind::from_label(kind).is_some()
    }
}
/// The input-independent result of [`OpenApi::preflight_details`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Preflight {
    /// The binding and context pass the input-independent checks.
    Ready,
    /// Every input would meet a refusal with this binding and context.
    Refused(Refusal),
    /// The context challenge predicted for the binding and context.
    Challenge(ContextChallenge),
}

impl<T> OpenApi<T> {
    /// Evaluate the same input-independent checks as the portable preflight.
    /// A refusal retains its reason. Ready means the binding and context pass
    /// those checks. An invocation still checks its input before dispatch.
    /// To judge many bindings of one source, use [`Self::prepare_source`].
    pub fn preflight_details(
        &self,
        request: &BindingRequest,
        control: &CancellationToken,
    ) -> Result<Preflight, InvocationError> {
        predicted(preflight(
            &self.options,
            request,
            control,
            |source, target| {
                self.prepare_scope(&source.kind(), source.data().as_ref(), target, control)
            },
        ))
    }
    /// Read `source` once, to judge many of its bindings against that reading.
    pub fn prepare_source(&self, source: Source, control: &CancellationToken) -> PreparedSource {
        PreparedSource {
            prepared: self.prepare(&source.kind(), source.data().as_ref(), control),
            options: self.options.clone(),
            source,
        }
    }
}

/// The method and path a binding's data names in its source's description. See
/// [`PreparedSource::request_line`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RequestLine {
    /// The method as a call sends it, such as `DELETE`. A method under
    /// `additionalOperations` keeps the description's own spelling.
    pub method: String,
    /// The path as the description writes it, such as `/orders/{id}`, without the server.
    pub path: String,
}

/// One source of one document, read by [`OpenApi::prepare_source`]. It answers only for
/// that document's bindings of that source.
pub struct PreparedSource {
    source: Source,
    options: Arc<crate::Options>,
    prepared: Result<Arc<analysis::Prepared>, crate::Error>,
}
impl PreparedSource {
    /// Why the source cannot be used, when a source check would not pass.
    pub fn error(&self) -> Option<&crate::Error> {
        self.prepared.as_ref().err()
    }
    /// The source's description as the client read it for calls, from JSON or YAML text or an
    /// embedded value. Its locations are places in the JSON form of that text. `None` when
    /// the source cannot be used, and [`Self::error`] then gives the reason. The type is the
    /// client's own, from the revision this adapter is built with.
    pub fn description(&self) -> Option<&dynamic_openapi_client::Document> {
        self.prepared.as_ref().ok().map(|p| &p.graph.document)
    }
    /// What [`OpenApi::preflight_details`] answers for one of the bindings, without context.
    /// A single preflight reads only its binding's target. This source was read in full, so
    /// where [`Self::error`] gives a reason, every binding meets it, also one whose own
    /// target could be read, as when the whole source is past a size limit.
    pub fn preflight_details(
        &self,
        binding: &str,
        control: &CancellationToken,
    ) -> Result<Preflight, InvocationError> {
        let document = self.source.document();
        document
            .binding(binding)
            .filter(|binding| binding.source_key() == self.source.key())
            .ok_or_else(InvocationError::binding_not_found)?;
        let request = BindingRequest::new(document.clone(), binding);
        predicted(preflight(&self.options, &request, control, |_, _| {
            self.prepared.clone()
        }))
    }
    /// The method and path of the request one of the bindings makes, so that a host can
    /// compare them before and after a change. It needs no input or context, and does not
    /// establish that a call would be sent: [`Self::preflight_details`] says more. The
    /// server, the query and the values a call puts into the path are not part of it.
    ///
    /// `None` when this cannot be told: the binding or source cannot be read, or the source
    /// has no such operation.
    ///
    /// Both texts are the description's own, at any length the source's limits allow and with
    /// any character. Whoever shows them needs to cut and escape them.
    pub fn request_line(&self, binding: &str) -> Option<RequestLine> {
        let (_, unit) = self.target(binding)?;
        Some(RequestLine {
            method: unit.operation.method().as_str().into(),
            path: unit.operation.path().into(),
        })
    }
    /// Inspect the request format of a binding's body before and after a source change.
    /// This looks only at the declaration and kind rules. An optional body can be
    /// omitted, and an elected format does not establish that a call will succeed.
    ///
    /// Returns `None` for an explicit `media`, no body, an unreadable
    /// binding, source or target, or a declaration with no comparable election.
    pub fn implicit_request_media(&self, binding: &str) -> Option<RequestMediaElection> {
        self.unnamed_body(binding)?.implicit_election()
    }
    /// The canonical media type the declaration establishes for the PATCH body of one of the
    /// bindings when its data names no `media`. A call may still be unable to send it.
    /// `None` when the binding names `media`, its target is not a PATCH or has no request
    /// body, no type is elected, or the binding or source cannot be read. The answer follows
    /// from the declaration alone and says nothing of a call's input, which may leave an
    /// optional body out.
    pub fn elected_patch_media(&self, binding: &str) -> Option<String> {
        let body = self.unnamed_body(binding).filter(|body| body.patch())?;
        match body.implicit_election()? {
            RequestMediaElection::Format(media) => Some(media),
            RequestMediaElection::Open => None,
        }
    }
    /// Whether the declaration leaves the format of one of the bindings' PATCH body, required
    /// or optional, to its `media`, which its data does not name. A call that supplies the
    /// body is refused. A call that leaves an optional body out still works, and a required
    /// body refuses every call. `false` also when this cannot be told, as for a binding or
    /// source that cannot be read.
    pub fn patch_media_open(&self, binding: &str) -> bool {
        self.unnamed_body(binding)
            .is_some_and(crate::media::RequestMedia::patch_format_open)
    }
    /// The request body on the invocation path when the binding names no `media`.
    fn unnamed_body(&self, binding: &str) -> Option<&crate::media::RequestMedia> {
        let (media_named, unit) = self.target(binding)?;
        if media_named {
            return None;
        }
        unit.profile.as_ref().ok()?.body.as_ref()
    }
    /// The operation one of the bindings names, and whether its data names a `media`.
    fn target(&self, binding: &str) -> Option<(bool, &analysis::Unit)> {
        let document = self.source.document();
        let binding = document
            .binding(binding)
            .filter(|binding| binding.source_key() == self.source.key())?;
        let p = self.prepared.as_ref().ok()?;
        let data = binding.value().get("data")?;
        let data = BindingData::for_kind(data, p.graph.kind).ok()?;
        let (_, unit) = p.selected_unit(&data.path, &data.method, data.additional)?;
        Some((data.media.is_some(), unit))
    }
}

fn predicted(result: Result<(), Stop>) -> Result<Preflight, InvocationError> {
    match result {
        Ok(()) => Ok(Preflight::Ready),
        Err(Stop::Refused(reason)) => Ok(Preflight::Refused(reason)),
        Err(Stop::Ended(error)) => match error.context_required() {
            Some(challenge) => Ok(Preflight::Challenge(challenge)),
            None => Err(error),
        },
    }
}

const SERVER: &str = "Choose the operation server to send the request to.";
const BASE: &str = "The operation's server URL is relative, with nothing to resolve it against. Supply a base URL.";
const LIVE_BASE: &str = "The operation's server comes from a resource on another origin. Supply a base URL to send the request there.";
const LIVE: &str = "The operation's server comes from a resource on another origin. Name it to send the request there.";
const BASE_REFUSED: &str = "The operation's server has no absolute HTTP(S) URL, and this host accepts no base URL (OA31-130).";
const LIVE_BASE_REFUSED: &str = "The operation's server comes from a resource on another origin, and this host accepts no base URL to name it (OA31-130).";

/// What can be refused before any input is read or the source is prepared: an unknown
/// kind, retired labels included, and binding data that is not valid under the kind, the
/// syntax of its expressions included.
fn admit(
    request: &BindingRequest,
    control: &CancellationToken,
) -> Result<openbindings::Binding, Stop> {
    let binding = binding(request)?;
    let kind = Kind::from_label(&binding.source().kind()).ok_or_else(|| {
        refused_because(
            "unsupported-kind",
            message!(
                "This implementation does not act on a source of the kind {:?}.",
                &*binding.source().kind()
            ),
            crate::Remedy::implementation("the binding's kind"),
        )
    })?;
    let data = binding.value().get("data").ok_or_else(data_absent)?;
    let data = BindingData::for_kind(data, kind).map_err(unacted_refusal)?;
    expression::check(&data.expressions, control)?;
    Ok(binding)
}

/// The refusal of a binding with no data, which the kinds require.
fn data_absent() -> Stop {
    refused_because(
        "binding-data-invalid",
        "The binding has no data (OA31-024).".into(),
        Remedy::binding_data(""),
    )
}

/// The refusal of binding data that is not valid under the kind, whose message says which
/// member is at fault.
pub(crate) fn unacted_refusal(unacted: Unacted) -> Stop {
    refused_because(
        "binding-data-invalid",
        message!(
            "The binding data is not valid: {} (OA31-024).",
            Message::from(unacted.cause)
        ),
        Remedy::binding_data(unacted.pointer),
    )
}

struct Elected<'s, 'c> {
    destination: Destination,
    applied: Option<String>,
    declared: Option<(&'s server::Server, server::Choice<'c>)>,
}

/// Elect an effective server from the caller's `server`, or the challenge or refusal the
/// kinds give instead: the base URL the client builds the target from, as the URL Standard
/// serializes it, its destination, and the server fields applied, as JSON text.
fn elect<'s, 'c>(
    p: &analysis::Prepared,
    profile: &'s analysis::Profile,
    supplied: &Supplied<'c>,
    options: &crate::Options,
) -> Result<Elected<'s, 'c>, Stop> {
    // A host that refuses a caller's base URL has no challenge offer one, and refuses a
    // server only one could stand for.
    let base_url = options.caller_base_url;
    let needs_base_url = |message: &str, refused: Message| {
        if base_url {
            challenge::base_url(
                message,
                Remedy::context("/server/baseUrl").stated(),
                options.result_bytes,
            )
        } else {
            refused_because(
                "server-needs-base-url",
                refused,
                Remedy::context("/server/baseUrl").stated(),
            )
        }
    };
    if profile.missing_swagger_base {
        return Err(needs_base_url(
            "The Swagger description and its location do not determine the scheme and host. Supply server.baseUrl including the complete base path.",
            "This Swagger operation needs a retrieval location or server.baseUrl with the complete base path.".into(),
        ));
    }
    let (server, choice) = match server::choose(&profile.servers, supplied.server, base_url)? {
        server::Chosen::Server(server, choice) => (server, choice),
        server::Chosen::Ask(offered, kept) => {
            // Swagger 2.0 offers only the schemes a `server.url` can name for this document
            // (OA20-035, OA31-130). The others take a base URL of the caller's own.
            let bytes = options.limits.target_bytes;
            let declared: Vec<_> = (offered.iter())
                .filter(|s| {
                    !s.swagger || s.nameable(p.location_origin.as_deref(), p.retrieved, bytes)
                })
                .map(|s| s.declared())
                .collect();
            if declared.is_empty() {
                return Err(needs_base_url(LIVE_BASE, LIVE_BASE_REFUSED.into()));
            }
            return Err(challenge::server(
                SERVER,
                Remedy::context("/server/url").stated(),
                &declared,
                &kept,
                &[],
                base_url,
                options.result_bytes,
            ));
        }
        server::Chosen::BaseUrl(Some(cause)) => {
            return Err(needs_base_url(
                &format!("The effective server cannot be used because {cause}. Supply a base URL."),
                message!(
                    "The effective server needs server.baseUrl because {}.",
                    Message::from(cause)
                ),
            ));
        }
        server::Chosen::BaseUrl(None) => return Err(needs_base_url(BASE, BASE_REFUSED.into())),
        server::Chosen::AmbiguousUrl => {
            return Err(needs_base_url(
                "The same server URL declares different variables. Supply a base URL (OA31-089).",
                "The same server URL declares different variables and needs server.baseUrl (OA31-089).".into(),
            ));
        }
    };
    // The destination keys the credentials: the origin of the server URL after election,
    // variable substitution and relative resolution. The client builds the target from the
    // URL Standard's serialization of that server URL.
    let destination = server.target(&choice, options.limits.target_bytes)?;
    // A server from a retrieved entry or a referenced resource goes only to the origin
    // of `location` as written unless context names the destination (OA31-094/095).
    if !server.admits_live(
        &choice,
        &destination,
        p.location_origin.as_deref(),
        p.retrieved,
    ) {
        // The caller may name any of Swagger 2.0's schemes that the rule then lets through,
        // such as `http` at the origin of `location` (OA20-035, OA31-130).
        if server.swagger {
            let bytes = options.limits.target_bytes;
            let offered: Vec<_> = (profile.servers.iter())
                .filter(|s| s.nameable(p.location_origin.as_deref(), p.retrieved, bytes))
                .map(server::Server::declared)
                .collect();
            if !offered.is_empty() {
                return Err(challenge::server(
                    LIVE,
                    Remedy::context("/server/url").stated(),
                    &offered,
                    &[],
                    &[],
                    base_url,
                    options.result_bytes,
                ));
            }
        }
        // An origin a relative server takes from its document's base is named only by a
        // base URL of the caller's own.
        let Some(names) = server.authority_variables() else {
            return Err(needs_base_url(LIVE_BASE, LIVE_BASE_REFUSED.into()));
        };
        // The origin's variables not yet supplied are asked for, and every variable already
        // chosen is required again unchanged.
        let missing: Vec<&str> = names
            .into_iter()
            .filter(|name| choice.supplied(name).is_none())
            .collect();
        return Err(challenge::server(
            LIVE,
            Remedy::context("/server/variables").stated(),
            &[server.declared()],
            &choice.kept(server),
            &missing,
            base_url,
            options.result_bytes,
        ));
    }
    Ok(Elected {
        destination,
        applied: choice.applied(server),
        declared: Some((server, choice)),
    })
}

/// The refusal of a target this implementation has no profile for, by its reason, saying
/// what a pull's report says of it: the rule or this implementation's limit, and what the
/// target's declarations show of it, naming only what the document declares.
fn unprofiled(
    p: &analysis::Prepared,
    unit: &analysis::Unit,
    failure: &analysis::ProfileFailure,
    control: &CancellationToken,
) -> Stop {
    let code = failure.code;
    let (message, remedy) = match crate::pull::explained(p, unit, code, None, false, control) {
        Ok((message, remedy, _)) => (message, remedy),
        Err(_) if control.is_cancelled() => return InvocationError::cancelled().into(),
        Err(_) => match crate::pull::profile_remedy(unit, code, control) {
            Ok(remedy) => (crate::reason::of(code).said().into(), remedy),
            Err(_) => return InvocationError::cancelled().into(),
        },
    };
    classified(code, message, failure.class, remedy)
}

/// The path, the method and whether it is an additional one, of the operation to prepare.
type Target<'a> = Option<(&'a str, &'a str, bool)>;

/// The binding a request names.
fn binding(request: &BindingRequest) -> Result<openbindings::Binding, Stop> {
    request
        .interface
        .binding(&request.binding)
        .ok_or_else(|| InvocationError::binding_not_found().into())
}

/// A binding's data and the prepared source and target it names, once what a call checks of
/// them before reading its input has passed: binding data the kinds and this implementation
/// act on, a source the adapter can prepare, a target the source enumerates whose profile
/// this implementation supports, and a member map and `media` the target can use.
fn bound<'d>(
    options: &crate::Options,
    request: &BindingRequest,
    binding: &'d openbindings::Binding,
    control: &CancellationToken,
    prepare: impl FnOnce(&Source, Target<'_>) -> Result<Arc<analysis::Prepared>, crate::Error>,
) -> Result<(BindingData<'d>, Arc<analysis::Prepared>, usize), Stop> {
    let data = binding.value().get("data").ok_or_else(data_absent)?;
    let source = binding.source();
    // A source that cannot be prepared refuses with the source's own code, as a check
    // reports it.
    let path = data.get("path").and_then(|v| v.as_str());
    let method = data
        .get("method")
        .or_else(|| data.get("additionalMethod"))
        .and_then(|v| v.as_str());
    let target = (
        path.as_deref().unwrap_or(""),
        method.as_deref().unwrap_or(""),
        data.get("additionalMethod").is_some(),
    );
    let p = prepare(&source, Some(target)).map_err(|error| denied(&error, control))?;
    let data = BindingData::for_kind(data, p.graph.kind).map_err(unacted_refusal)?;
    let target = p.selected_unit(&data.path, &data.method, data.additional);
    if data.additional
        && (target.is_none_or(|(_, u)| {
            u.profile
                .as_ref()
                .is_err_and(|f| f.code == "ambiguous-path-item-merge")
        }) || data.method == "CONNECT")
    {
        return Err(p.additional_method(&data.path, &data.method));
    }
    if target.is_none_or(|(_, unit)| unit.profile.is_err())
        && let Some(needs) = p.unread_path_item(&data.path)
    {
        let (message, remedy) = crate::needs::bound_path_item(&data.path, &needs);
        return Err(refused_because(
            crate::needs::PATH_ITEM_RESOURCE_MISSING,
            message,
            remedy,
        ));
    }
    let (unit_index, unit) = target.ok_or_else(|| {
        if let Some((message, remedy)) = p.missing_method(&data.path, &data.method) {
            return refused_because("target-absent", message, remedy);
        }
        refused_because(
            "target-absent",
            message!(
                "The source has no operation at the binding's path {:?} and method {}.",
                &*data.path,
                &*data.method
            ),
            crate::Remedy::binding_data("/path"),
        )
    })?;
    let profile = unit
        .profile
        .as_ref()
        .map_err(|failure| unprofiled(&p, unit, failure, control))?;
    if let Some(failure) = &profile.server_failure
        && !(options.caller_base_url
            && request
                .context
                .as_ref()
                .is_some_and(|context| context.value().value().at("/server/baseUrl").is_some()))
    {
        return Err(unprofiled(&p, unit, failure, control));
    }
    // Check the static slots and any media match already required by the declaration.
    if let Some((reason, class, said, remedy)) = data.unusable_because(profile) {
        let class = class.or(crate::reason::of(reason).class);
        return Err(classified(reason, said, class, remedy));
    }
    Ok((data, p, unit_index))
}

/// The base URL a call builds its target from, its destination and the server fields the
/// attempt applied, as JSON text, from the checked context: a base URL of the caller's own
/// where the host accepts one, which names the destination itself, else the effective
/// server [`elect`] chooses.
fn destination<'s, 'c>(
    p: &analysis::Prepared,
    profile: &'s analysis::Profile,
    supplied: &Supplied<'c>,
    options: &crate::Options,
) -> Result<Elected<'s, 'c>, Stop> {
    match &supplied.base_url {
        Some(_) if !options.caller_base_url => Err(refused_because(
            "caller-base-url-refused",
            "Context gives server.baseUrl, and this host accepts no base URL. Name a declared server at server.url.".into(),
            Remedy::context("/server/url").stated(),
        )),
        Some((base, written)) => {
            let destination = Destination::of(base.clone()).ok_or_else(|| {
                refused_because(
                    "base-url-invalid",
                    crate::context::BASE_URL_INVALID.into(),
                    Remedy::context("/server/baseUrl"),
                )
            })?;
            let applied = format!("{{\"baseUrl\":{written}}}");
            Ok(Elected { destination, applied: Some(applied), declared: None })
        }
        None => elect(p, profile, supplied, options),
    }
}

/// What a preflight predicts from the binding and the context alone, without input: the
/// server or credential challenge a call would complete with, `None` when it needs neither,
/// or the refusal every call of the binding with this context meets, whatever its input.
fn preflight(
    options: &crate::Options,
    request: &BindingRequest,
    control: &CancellationToken,
    prepare: impl FnOnce(&Source, Target<'_>) -> Result<Arc<analysis::Prepared>, crate::Error>,
) -> Result<(), Stop> {
    let binding = admit(request, control)?;
    let (data, p, unit_index) = bound(options, request, &binding, control, prepare)?;
    // A required body whose election the binding's `media`, naming none, leaves undecided
    // refuses every call before context: an omitted one as absent, a supplied one where
    // `content` elects, with the class it gives a choice only the author can make
    // (OA31-033). The preflight states that refusal, the first a supplied body meets. It is
    // not a promise that naming a `media` alone lets the call go on: a key or a schema at
    // fault beside the choice, such as a malformed key or forms that admit no object, can
    // still refuse the elected body later, and a pull, which judges the declaration and not a
    // call, can name that fault first. Only a prediction that a call goes on, Ready or a
    // challenge, takes that reason, so a refusal predicted first keeps its own.
    // Unusable declarations, media the client cannot read, excluded content and an already
    // cancelled preflight keep theirs.
    let profile = p.units[unit_index]
        .profile
        .as_ref()
        .expect("bound checked the profile");
    let unchosen = profile
        .body
        .as_ref()
        .filter(|_| profile.body_required && data.media.is_none())
        .and_then(|declared| content_media(declared, None).err())
        .filter(|stop| match stop {
            Stop::Refused(why) => why.class() == Some(crate::RefusalClass::CannotBeSent),
            Stop::Ended(_) => false,
        });
    let outcome = predict(options, request, control, data, p, unit_index);
    let goes_on = outcome.as_ref().err().is_none_or(asks_for_context);
    match unchosen {
        Some(stop) if goes_on && !control.is_cancelled() => Err(stop),
        _ => outcome,
    }
}

/// [`preflight`] once the target is bound: the constants, the context, the limits, the
/// security selection and the client's own target probes, in that order.
fn predict(
    options: &crate::Options,
    request: &BindingRequest,
    control: &CancellationToken,
    data: BindingData<'_>,
    p: Arc<analysis::Prepared>,
    unit_index: usize,
) -> Result<(), Stop> {
    let unit = &p.units[unit_index];
    let profile = unit.profile.as_ref().expect("bound checked the profile");
    // A member map's constants are in every call, so one a call refuses at step 3
    // refuses them all.
    let (emitted, mut totals) = constant_defects(&data, &p, profile, options, control)?;
    // A member map whose body is a constant gives every call the same body, whatever its
    // parameter slots take. A call checks that body for Swagger 2.0 `readOnly` members before
    // it reads context, so a member it refuses refuses every call. A body taking input is
    // checked only in the call.
    if let Some(map) = data.input
        && profile
            .body
            .as_ref()
            .and_then(|b| b.swagger_body())
            .is_some()
        && let Some(crate::binding::Slot::Const(value)) = map
            .get("body")
            .and_then(|s| crate::binding::Slot::read(s, true))
    {
        let body = request::Body::Value(value);
        let (client, relay) = crate::relay(control);
        let found = read_only_member(&p, profile, &body, None, options, control, &client);
        drop(relay);
        found?;
    }
    // A required or constant body whose generated Content-Type the optional parameter rules
    // out refuses every call, whatever slots the member map gives.
    if let Some(stop) = crate::content_type::foreseen(profile, &data) {
        return Err(stop);
    }
    let supplied = Supplied::read(
        request.context.as_ref().map(|c| c.value().value()),
        options.context_bytes,
    )?;
    // A call elects its body's media type before the client builds anything, so a required
    // body whose election fails is refused before whatever the client would refuse.
    let first = |stop: Stop| {
        profile
            .body
            .as_ref()
            .filter(|_| profile.body_required)
            .and_then(|declared| content_media(declared, data.media.as_deref()).err())
            .unwrap_or(stop)
    };
    // What the client refuses of the constants, as far as the server and security are known.
    let refused = |elected: Option<&Elected<'_, '_>>, selected, explicit_choice| {
        let refusal = refused_constant(
            &data,
            &p,
            unit,
            elected,
            (selected, explicit_choice),
            options,
            control,
        );
        if control.is_cancelled() {
            return Err(InvocationError::cancelled().into());
        }
        refusal.map_or(Ok(()), |stop| Err(first(stop)))
    };
    let elected = match destination(&p, profile, &supplied, options) {
        Ok(elected) => elected,
        Err(stop) => {
            if asks_for_context(&stop) {
                refused(None, None, None)?;
            }
            return Err(stop);
        }
    };
    // Every call counts the base URL with its values, as the constants are counted.
    totals.text(elected.destination.base.len());
    totals.check(&options.limits)?;
    let mut explicit_choice = None;
    let selected = security::select(
        security::Selection {
            profile,
            supplied: &supplied,
            destination: &elected.destination,
            server: elected.applied.as_deref(),
            emitted: &emitted,
            totals,
        },
        &mut explicit_choice,
        options,
        control,
    );
    // When the literal path and chosen base might already be too large,
    // ask the client to check that fixed portion before predicting readiness.
    // A request can supply additional parameters. It cannot shorten this path.
    // Leave challenges and earlier, inconclusive builder errors alone.
    if selected.is_ok()
        && profile.shared_keys.is_empty()
        && !profile.parameters.contains_key("querystring")
        && elected
            .destination
            .base
            .len()
            .saturating_add(data.path.len())
            > options.limits.target_bytes
        && !data.path.contains(['{', '?', '#'])
    {
        use crate::diagnostics::{Code, DiagnosticContext, DiagnosticReason, LimitKind};
        let (cancel, _relay) = crate::relay(control);
        let native = request::identity(None, &options.limits, profile.kind)?;
        let input = unit.operation.request().cancellation(cancel.clone());
        let probe =
            at_destination(input, &p, unit, &data.path, &native, &elected, &cancel)?.prepare();
        if control.is_cancelled() {
            return Err(InvocationError::cancelled().into());
        }
        if let Err(error) = probe
            && error.code() == Code::Limit
            && matches!(error.context(), Some(DiagnosticContext::PreparedRequest))
            && matches!(
                error.reason(),
                Some(DiagnosticReason::Limit { kind: LimitKind::TargetBytes, actual, maximum, .. }) if actual > maximum
            )
        {
            return Err(first(unbuildable(&error, &native, &data.path)));
        }
    }
    match selected {
        Ok(selected) => refused(Some(&elected), Some(selected), explicit_choice),
        Err(stop) => {
            if asks_for_context(&stop) {
                refused(Some(&elected), None, explicit_choice)?;
            }
            Err(stop)
        }
    }
}

/// The server a request is prepared for while the caller has yet to choose one. Nothing is sent.
const UNCHOSEN_SERVER: &str = "https://preflight.invalid";

/// Whether a call stops to ask for a server or a credential.
fn asks_for_context(stop: &Stop) -> bool {
    matches!(stop, Stop::Ended(error) if error.code() == "CONTEXT_REQUIRED")
}

/// Check whether a constant prevents every call of this member map.
/// The client prepares a request with known server and credential data
/// and stand-ins for required inputs. Separately, a fixed query form may
/// require a field that no available key can supply. Never infer that
/// requirement from a stand-in. Nothing is sent. An inconclusive check
/// returns `None` even if the call might still fail.
fn refused_constant(
    data: &BindingData<'_>,
    p: &analysis::Prepared,
    unit: &analysis::Unit,
    elected: Option<&Elected<'_, '_>>,
    (selected, explicit_choice): (Option<security::Selected<'_>>, Option<usize>),
    options: &crate::Options,
    control: &CancellationToken,
) -> Option<Stop> {
    let profile = unit.profile.as_ref().ok()?;
    let limits = &options.limits;
    let stand_ins = request::StandIns::default();
    let mut native = request::mapped(data.input?, None, limits).ok()?;
    if native.is_empty() {
        return None;
    }
    // A constant whole form fixes all its members. A stand-in for an
    // unknown form must never be used to prove a credential impossible.
    let fixed = if profile.whole_query.is_some()
        && native.supplied_query_form()
        && !profile.shared_keys.is_empty()
    {
        Some(request::emitted(Some(&native), true, profile, &data.path).ok()?)
    } else {
        None
    };
    // A stand-in, or a credential where the input may give its value instead, can add to what
    // a limit counts, so a limit passed beside one proves nothing of every call.
    let exact = !native.stand_in(profile, &stand_ins) && profile.shared_keys.is_empty();
    let (cancel, _relay) = crate::relay(control);
    let input = unit.operation.request().cancellation(cancel.clone());
    let mut reading = crate::form::QueryRead::new(&p.document, limits, control, &cancel);
    let (mut input, _) = request::parameter_fields(
        &native,
        &mut reading,
        profile,
        limits,
        control,
        input,
        Some(data),
    )
    .ok()?;
    if let Some(body) = native.given_body().ok()? {
        // Headers from the input can refuse the constant body, and can complete it.
        if data.input.is_some_and(crate::binding::headers_from_input) {
            return None;
        }
        let (media, sent, _) = content(&body, &p.document, profile, data, limits, None).ok()?;
        input = with_body(input, media, sent, &body.names, profile, data);
    }
    input = match elected {
        Some(elected) => {
            at_destination(input, p, unit, &data.path, &native, elected, &cancel).ok()?
        }
        None => input.base_url(UNCHOSEN_SERVER),
    };
    // A call that is still to ask for context refuses only what `input_refusal` admits.
    let settled = selected.is_some();
    if let Some(selected) = selected {
        input = selected.apply(input);
    }
    if let Err(diagnostic) = input.prepare()
        && (settled || input_refusal(&diagnostic, elected.is_some()))
        && (exact || diagnostic.code() != crate::diagnostics::Code::Limit)
        && refuses_constant(&diagnostic, &native, profile)
    {
        return Some(unpreparable(&diagnostic, &native, data, profile));
    }
    let fixed = fixed?;
    native
        .check_nested_query_key(
            profile,
            &fixed,
            explicit_choice,
            data.query_part_media,
            &mut reading,
        )
        .err()
}

/// Whether the client refused a constant of `native`, which holds constants and stand-ins: a
/// parameter, a member of a form or the form itself, or the path the constants alone complete.
/// A value that a credential supplied is not one.
fn refuses_constant(
    error: &crate::Diagnostic,
    native: &request::Native<'_>,
    profile: &analysis::Profile,
) -> bool {
    use crate::diagnostics::{Code, DiagnosticContext as At, DiagnosticReason};
    match error.context() {
        Some(At::Parameter { location, name, .. }) => {
            native.gives_constant(place(*location), name, profile)
        }
        Some(At::PreparedRequest) => {
            error.code() == Code::InvalidDestination && native.path_is_constant()
        }
        context => {
            error.query_form_credential() != Some(true)
                && (matches!(context, Some(At::FormField { .. } | At::Part { .. }))
                    || matches!(error.reason(), Some(DiagnosticReason::Form(_))))
        }
    }
}

/// Give the client a body as the content table wrote it.
fn with_body(
    input: dynamic_openapi_client::RequestBuilder,
    media: Cow<'_, str>,
    sent: Sent,
    names: &request::FileNames,
    profile: &analysis::Profile,
    data: &BindingData<'_>,
) -> dynamic_openapi_client::RequestBuilder {
    match sent {
        Sent::Json(body) => input.media(media).json_exact(&body),
        Sent::Octets(octets) => input.media(media).raw_body(octets),
        Sent::Written(octets) => input.media(media).serialized_body(octets),
        Sent::Fields(fields, nested) => {
            form_body(input, media, &fields, nested, names, profile, data)
        }
        Sent::List(crate::form::lists::List::Unnamed(parts)) => input.media(media).multipart(parts),
        Sent::List(crate::form::lists::List::FormData(items)) => {
            input.media(media).form_items(items)
        }
        // Each media-branch field's parts, which the builder copies as it admits the fields,
        // and each style-branch field's exact value, which the client serializes into parts
        // without `Content-Type`.
        Sent::Multipart(fields) => {
            let parts = crate::form::client_parts(&fields);
            input
                .media(media)
                .form_fields(crate::form::client_fields(&fields, &parts))
        }
    }
}

/// Give the client a form body's logical fields, each with the media type `partMedia` chooses.
fn form_body(
    input: dynamic_openapi_client::RequestBuilder,
    media: Cow<'_, str>,
    fields: &[(String, Value)],
    nested: crate::form::lists::Nested,
    names: &request::FileNames,
    profile: &analysis::Profile,
    data: &BindingData<'_>,
) -> dynamic_openapi_client::RequestBuilder {
    // Each part's chosen media, read here so a choice outlives its lookup.
    let choices: Vec<_> = crate::binding::part_types(data.part_media).collect();
    crate::form::send_fields(
        input.media(media),
        None,
        fields,
        |name| crate::form::chosen(&choices, name),
        crate::form::Details {
            names: Some(names),
            nested,
        },
        data.array_format,
        profile.kind == Kind::OpenApi32,
    )
}

/// The value with which the Swagger 2.0 header parameter `Accept` is sent as `line`. For an
/// array it is `line` split at the separator that joins the items again, so that no item holds
/// it (OA20-025).
fn accept_value(line: &str, profile: &analysis::Profile) -> serde_json_compat::Value {
    let slot = ("header", "accept".to_owned());
    match (profile.swagger_arrays.get(&slot)).and_then(|array| array.delimiter) {
        Some(delimiter) => line.split(delimiter).collect(),
        None => line.into(),
    }
}

fn acceptance(
    operation: &dynamic_openapi_client::Operation,
    profile: &analysis::Profile,
    data: &BindingData<'_>,
) -> Result<Option<Header>, Stop> {
    let selected = data.response_media.as_ref().map(|m| m.canonical());
    if let Some(line) =
        (profile.responses).swagger_accept(selected.as_deref(), !data.failure.is_empty())
    {
        return Ok(line.map(|line| Header::new("accept", line)));
    }
    // Without a selection, under 3.2, the declared ranges the kind can read once it has left
    // out what no response of the operation can be read in (OA32-021). Otherwise the client's.
    if selected.is_none()
        && let Some(line) = profile.responses.accept()
    {
        return Ok(line.map(|line| Header::new("accept", line)));
    }
    let failures: Vec<u16> = if data.failure.is_empty() {
        vec![]
    } else {
        (300..600)
            .filter(|&status| data.failure.iter().any(|f| f.matches(status)))
            .collect()
    };
    let line = operation
        .accept(selected.as_deref(), &failures)
        .map_err(|e| {
            unbuildable_refusal(
                &e,
                unbuildable_class(e.code(), e.reason()),
                crate::diagnostic::client_limit(&e).map_or_else(
                    || Remedy::binding_data("/responseMedia"),
                    Remedy::implementation_limit,
                ),
            )
        })?;
    Ok(selected
        .and_then(|selected| profile.responses.accept_with_failures(&selected, &failures))
        .map(|line| Header::new("accept", line))
        .or(line))
}

fn at_destination(
    input: dynamic_openapi_client::RequestBuilder,
    p: &analysis::Prepared,
    unit: &analysis::Unit,
    path: &str,
    native: &request::Native<'_>,
    elected: &Elected<'_, '_>,
    cancellation: &Cancellation,
) -> Result<dynamic_openapi_client::RequestBuilder, Stop> {
    // The client compares concrete keys at each operation's declared servers. An
    // explicit base URL replaces those servers, including the alternatives.
    let template_path = dynamic_openapi_client::inspect::path_components(path)
        .0
        .contains('{');
    let election = match elected.declared.as_ref().filter(|_| template_path) {
        // Swagger 2.0 declares no `servers`: the client derives them from `schemes`,
        // `host` and `basePath`, and the effective server is found among those. A
        // server the client does not derive is refused, never guessed.
        Some((server, choice))
            if p.document.edition() == Ok(dynamic_openapi_client::inspect::Edition::Swagger20) =>
        {
            let index = unit
                    .operation
                    .servers_with_cancellation(cancellation)
                    .map_err(|diagnostic| unbuildable(&diagnostic, native, path))?
                    .iter()
                    .position(|entry| entry.url == server.url)
                    .ok_or_else(|| {
                        classified(
                            "request-unbuildable",
                            "The effective server is not one the client derives from the Swagger document.".into(),
                            crate::RefusalClass::NotSupported,
                            Remedy::implementation("Swagger 2.0 server election"),
                        )
                    })?;
            Some((index, server, choice))
        }
        declared => declared.and_then(|(server, choice)| {
            let servers = unit.operation.inspect().servers?;
            let index = servers.elements()?.position(|entry| {
                entry
                    .get("url")
                    .is_some_and(|v| v.as_str() == Some(server.url.as_str()))
            })?;
            Some((index, server, choice))
        }),
    };
    Ok(if let Some((index, server, choice)) = election {
        let mut selected = input.server(index);
        for (name, value) in choice.used(server) {
            if let Some(text) = value.as_str() {
                selected = selected.server_variable(name, text);
            }
        }
        selected
    } else {
        input.base_url(&elected.destination.base)
    })
}

fn prepare_request<T>(
    provider: &OpenApi<T>,
    request: &BindingRequest,
    value: Option<&JsonValue>,
    control: &CancellationToken,
    cancellation: &Cancellation,
) -> Result<(PreparedRequest, Plan), Stop> {
    let options = &provider.options;
    let binding = binding(request)?;
    let (data, p, unit_index) = bound(options, request, &binding, control, |source, target| {
        provider.prepare_scope(&source.kind(), source.data().as_ref(), target, control)
    })?;
    let unit = &p.units[unit_index];
    let profile = unit.profile.as_ref().expect("bound checked the profile");
    let made = data.expressions.input.as_deref();
    let evaluated = made
        .map(|text| expression::input(text, value, &options.limits, control))
        .transpose()?;
    let value = match &evaluated {
        Some(evaluated) => evaluated.as_ref(),
        None => value,
    };
    // The value of a required Swagger 2.0 `Accept` parameter the request leaves out (OA20-032).
    let filled = (profile.fills_accept)
        .then(|| {
            let accept = acceptance(&unit.operation, profile, &data)?;
            let line = accept
                .as_ref()
                .map(|line| String::from_utf8_lossy(line.value()));
            let text = accept_value(line.as_deref().unwrap_or("*/*"), profile).to_string();
            Ok::<_, Stop>(JsonValue::parse(text).expect("JSON text"))
        })
        .transpose()?;
    // With `generated`, a supplied Swagger 2.0 `Accept` parameter gives way to the kind's field.
    let prepare = |generated: bool| {
        // The native request, and every check that needs no context, come before any
        // challenge: a request that can be refused is refused, never challenged first.
        if !profile.shared_keys.is_empty() && value.is_some_and(JsonValue::has_duplicate_names) {
            return Err(refused_because(
                "input-duplicate-name",
                "The input names an object member twice. Send each member once.".into(),
                Remedy::input("").stated(),
            ));
        }
        let mut native = match data.input {
            Some(map) => request::mapped(map, value, &options.limits)?,
            None => request::identity(value, &options.limits, profile.kind)?,
        };
        if let Some(filled) = &filled {
            native.fill_accept(filled, profile);
        }
        // A Swagger 2.0 `Accept` parameter's value goes in place of the field (OA20-032).
        let replaced = profile.kind == Kind::Swagger20 && native.gives_header("accept");
        if generated && let Some(accept) = acceptance(&unit.operation, profile, &data)? {
            let text = accept_value(&String::from_utf8_lossy(accept.value()), profile).to_string();
            native.accept = request::client_value(&text, &options.limits).ok();
        }
        let input = unit.operation.request().cancellation(cancellation.clone());
        let mut reading =
            crate::form::QueryRead::new(&p.document, &options.limits, control, cancellation);
        let (mut input, mut totals) = request::parameters(
            &native,
            &mut reading,
            profile,
            &options.limits,
            control,
            input,
            Some(&data),
        )?;
        // The body becomes content under the media type chosen, by the content table's first
        // row that matches.
        let given = native.given_body()?;
        let form = profile.form.as_ref().filter(|_| native.form);
        if given.is_none() && form.is_none() {
            (native.file_names()?).none("the request gives no body")?;
            no_part_headers(&native.part_headers(), "the request gives no body")?;
        }
        let body = match (&given, form) {
            (Some(body), _) => Some(content(
                body,
                &p.document,
                profile,
                &data,
                &options.limits,
                Some(request),
            )?),
            (None, Some(form)) => {
                let (media, octets) = form.content(&native, profile, &data, &options.limits)?;
                let mut totals = request::Totals::default();
                totals.text(media.len());
                Some((Cow::Owned(media), Sent::Written(octets), totals))
            }
            (None, None) => None,
        };
        // The client's totals over the call's values, so far as they are known before context:
        // the parameters, the body and the `Accept` line.
        if let Some((_, _, taken)) = &body {
            totals.add(*taken);
        }
        let accept = acceptance(&unit.operation, profile, &data)?;
        let withheld = replaced && accept.is_some();
        let accept = accept.filter(|_| !replaced);
        if let Some(accept) = &accept {
            totals.text("Accept".len().saturating_add(accept.value().len()));
        }
        totals.check(&options.limits)?;
        // A Swagger 2.0 `readOnly` property is never sent, so no context can repair it.
        if let Some(body) = &native.body {
            read_only_member(
                &p,
                profile,
                body,
                native.body_at.as_deref(),
                options,
                control,
                cancellation,
            )?;
        }
        // The field generated for the body respects a Content-Type parameter and names the type
        // a value for it does, which no context can repair. A boundary the client frames is judged once
        // it is chosen, before the request is sent.
        let reframed = match &body {
            Some((media, sent, _)) => {
                use crate::content_type::Generated;
                let framed = matches!(sent, Sent::Multipart(_))
                    || matches!(sent, Sent::List(_))
                    || matches!(sent, Sent::Fields(..))
                        && crate::media::Media::parse(media)
                            .is_some_and(|m| m.is("multipart", "form-data"));
                let generated = if framed {
                    Generated::Framed(media)
                } else {
                    Generated::Exact(media)
                };
                let media = data.media.as_deref();
                crate::content_type::before_context(profile, generated, media, &native)?
            }
            None => false,
        };
        // The context is admitted whole and checked before any member is used.
        let supplied = Supplied::read(
            request.context.as_ref().map(|c| c.value().value()),
            options.context_bytes,
        )?;
        let emitted = request::emitted(Some(&native), true, profile, &data.path)?;
        // Every other parameter that is also an API key was refused with its own name.
        if profile.trace && emitted.keys.len() > profile.fixed_keys.len() {
            return Err(refused_because(
                analysis::TRACE_UNSENDABLE,
                "TRACE cannot send a query form member that is also an API key (OA31-109).".into(),
                native.parameter_remedy("querystring", None),
            ));
        }
        if let Some((media, sent, _)) = body {
            let names = given.map(|given| given.names).unwrap_or_default();
            input = with_body(input, media, sent, &names, profile, &data);
        }
        if let Some(accept) = accept {
            input = input.header(accept);
        }
        // Keep existing refusals, including the path probes, ahead of a
        // field that rules out both sending and asking for more context.
        let mut check_query = |explicit_choice| {
            native.check_nested_query_key(
                profile,
                &emitted,
                explicit_choice,
                data.query_part_media,
                &mut reading,
            )
        };
        let elected = match destination(&p, profile, &supplied, options) {
            Ok(server) => server,
            Err(stop) => {
                if asks_for_context(&stop) {
                    if let Err(diagnostic) = input.base_url(UNCHOSEN_SERVER).prepare()
                        && input_refusal(&diagnostic, false)
                    {
                        return Err(unpreparable(&diagnostic, &native, &data, profile));
                    }
                    check_query(None)?;
                }
                return Err(stop);
            }
        };
        // The base URL counts too, and is known before any credential is asked for, as are the
        // scheme names and origin each credential adds and the values context already holds,
        // which the security selection counts. Past that only a credential value context does
        // not hold yet adds to the totals, and a refusal for it comes after the answer that
        // supplies it.
        totals.text(elected.destination.base.len());
        totals.check(&options.limits)?;
        input = at_destination(input, &p, unit, &data.path, &native, &elected, cancellation)?;
        let Elected {
            destination,
            applied,
            ..
        } = elected;
        let mut explicit_choice = None;
        let selected = security::select(
            security::Selection {
                profile,
                supplied: &supplied,
                destination: &destination,
                server: applied.as_deref(),
                emitted: &emitted,
                totals,
            },
            &mut explicit_choice,
            options,
            control,
        );
        let selected = match selected {
            Ok(selected) => selected,
            Err(stop) => {
                if asks_for_context(&stop) {
                    if let Err(error) = input.prepare()
                        && input_refusal(&error, true)
                    {
                        // A credential cannot repair a path that selects another operation.
                        return Err(unpreparable(&error, &native, &data, profile));
                    }
                    check_query(explicit_choice)?;
                }
                return Err(stop);
            }
        };
        if profile.distinct.len() == 1 {
            check_query(None)?;
        }
        let sources = selected.credential_sources(profile);
        input = selected.apply(input);
        // The client refuses a request it cannot build within its limits or from what it was
        // given.
        let prepared = match dynamic_openapi_client::advanced::prepare(input).0 {
            Ok(prepared) => prepared,
            Err(diagnostic) => {
                native.check_rejected_query_key(
                    &diagnostic,
                    profile,
                    &sources,
                    data.query_part_media,
                    &mut reading,
                )?;
                return Err(unpreparable(&diagnostic, &native, &data, profile));
            }
        };
        native.check_nested_query_choices(
            profile,
            &sources,
            data.query_part_media,
            &mut reading,
        )?;
        if reframed {
            crate::content_type::after_framing(profile, &prepared, data.media.as_deref())?;
        }
        // A header parameter is one field line whose value is visible US-ASCII, space and tab,
        // not beginning or ending with space or tab.
        if let Some(header) = prepared.headers().iter().find(|h| {
            profile.declares("header", h.name()) && !request::ascii_field_value(h.value())
        }) {
            let slot = ("header", header.name().to_ascii_lowercase());
            let name = profile.declared_name(slot.0, &slot.1);
            let remedy = profile
                .shared_keys
                .get(&slot)
                .and_then(|schemes| sources.remedy(schemes, &destination.canonical))
                .unwrap_or_else(|| native.parameter_remedy("header", Some(name)));
            return Err(request::value_problem(
                "header",
                name,
                request::FIELD_VALUE.into(),
                remedy,
            ));
        }
        check_serialized_target(prepared.target(), &native)?;
        let alternatives =
            security::reauthentication_options(profile, &destination, options, &emitted, &supplied);
        let reauthentication = (!alternatives.is_empty()).then_some(Reauthentication {
            alternatives,
            fields: emitted,
            destination,
            server: applied,
        });
        Ok((prepared, reauthentication, withheld))
    };
    let (prepared, reauthentication, withheld) = prepare(false).map_err(|stop| {
        let stop = match made {
            Some(_) => expression::made(stop, value),
            None => stop,
        };
        request::protect_credentials(stop, data.input, value, profile)
    })?;
    // Where this fails, a later request to another origin has no `Accept`.
    let generated_accept = withheld
        .then(|| prepare(true).ok().map(|(request, _, _)| request))
        .flatten();
    let mut files = Vec::new();
    if data.response_records && p.kind == Kind::Swagger20 {
        for status in 200..300 {
            if declared(&p, &prepared, status, cancellation)? == response::Declared::File {
                files.push(status);
            }
        }
    }
    Ok((
        prepared,
        Plan {
            prepared: p,
            files,
            unit: unit_index,
            failure: data.failure,
            response_media: data.response_media,
            response_records: data.response_records,
            output: data.output.as_ref().map(response::Output::of),
            output_expression: data.expressions.output.map(Cow::into_owned),
            failure_expression: data.expressions.failure.map(Cow::into_owned),
            reauthentication,
            generated_accept,
        },
    ))
}

/// The refusal of a Swagger 2.0 body that gives a member its schema declares `readOnly`, or
/// one a reference that does not resolve leaves undecided ([`read_only::ReadOnly::member`]).
/// `at` is where the body is in the input value, `None` for a literal of the binding.
fn read_only_member(
    p: &analysis::Prepared,
    profile: &analysis::Profile,
    body: &request::Body<'_>,
    at: Option<&str>,
    options: &crate::Options,
    control: &CancellationToken,
    cancellation: &Cancellation,
) -> Result<(), Stop> {
    let Some(schema) = profile
        .body
        .as_ref()
        .and_then(|declared| declared.swagger_body())
    else {
        return Ok(());
    };
    let work = options.limits.schema_fact_work;
    let mut walk = read_only::ReadOnly::new(&p.document, control, cancellation, work);
    let Some((member, declared)) = walk.member(body.view(), schema)? else {
        return Ok(());
    };
    let place = match at {
        Some(at) => message!("The body member at {:?}", format!("{at}{member}")),
        None => message!("The member at {:?} of the binding's literal body", member),
    };
    Err(match declared {
        read_only::Declared::ReadOnly(declared) => classified(
            "body-unsendable",
            message!(
                "{} is a property its Swagger 2.0 schema declares readOnly at {:?}, which a request must not send. Leave it out.",
                place,
                declared
            ),
            crate::RefusalClass::CannotBeSent,
            body_place(at, &member),
        ),
        read_only::Declared::Unresolved(reference) => refused_because(
            "parameter-declaration-unusable",
            message!(
                "{} may be a readOnly property or hold one: the Swagger 2.0 body schema's reference at {:?}, which decides that, does not resolve.",
                place,
                reference
            ),
            Remedy::description(reference),
        ),
    })
}

/// The `Content-Type` a body is sent with and the applicable key's form, as [`content`]
/// elects them before it reads the body: a selection the kind excludes refuses, and so
/// does one that neither the declarations nor the binding's `media` make (OA31-033).
/// [`preflight`] weighs the same election for a required body without `media`.
fn content_media<'p>(
    declared: &'p crate::media::RequestMedia,
    media: Option<&'p str>,
) -> Result<(&'p str, crate::media::Form<'p>), Stop> {
    if let Some(choice) = declared.excluded_choice(media) {
        return Err(classified(
            "body-unsendable",
            choice.cause,
            crate::RefusalClass::Excluded,
            choice.remedy,
        ));
    }
    declared.elect(media).ok_or_else(|| {
        // An invalid declaration or a mismatched binding selector is unusable, as is a binding
        // that leaves the type to a sole malformed key. Without a selector, a supplied body can
        // require a choice, also for a PATCH under such a key (OA31-033).
        let class = if declared.unusable()
            || media.is_some()
            || declared.sole_malformed && !declared.patch()
        {
            crate::RefusalClass::Unusable
        } else if declared.all_media_unreadable() {
            crate::RefusalClass::NotSupported
        } else {
            crate::RefusalClass::CannotBeSent
        };
        let media_remedy = if declared.unusable() {
            Remedy::description(declared.content_pointer())
        } else if declared.all_media_unreadable() {
            Remedy::implementation("the declared request media")
        } else if media.is_none() {
            Remedy::binding_data("/media").stated()
        } else {
            Remedy::binding_data("/media")
        };
        classified(
            "request-media-unchosen",
            declared.unchosen(media),
            class,
            media_remedy,
        )
    })
}

/// A body's content under the media type chosen, by the content table's first row that
/// matches, with the `Content-Type` it is sent with: the media `media` names, or the
/// declarations' own choice, which must be one the client reads, followed by
/// `; charset=utf-8` for non-ASCII text under `text/plain` with no `charset` (OA31-036,
/// OA31-074). With them, what the client
/// counts of the media type and the body's values ([`request::Totals`]): a JSON body's
/// text, each multipart field's name and each value it is given, and nothing of octets.
/// `at` is where the body is in the input value, `None` for a literal of the binding, which
/// a refusal of content that cannot be sent names with the media type and the reason.
fn content<'p>(
    given: &request::GivenBody<'_>,
    document: &dynamic_openapi_client::Document,
    profile: &'p analysis::Profile,
    data: &'p BindingData<'_>,
    limits: &dynamic_openapi_client::Limits,
    invocation: Option<&BindingRequest>,
) -> Result<(Cow<'p, str>, Sent, request::Totals), Stop> {
    let request::GivenBody {
        content_type,
        body,
        at,
        names,
        headers,
    } = given;
    let at = *at;
    if profile.trace {
        return Err(refused_because(
            analysis::TRACE_UNSENDABLE,
            Message::from("A TRACE request carries no content (OA31-109). Leave the body out."),
            body_place(at, "").stated(),
        ));
    }
    let what = match at {
        Some(_) => "The request gives a body",
        None => "The binding's member map gives a constant body",
    };
    let declared = (profile.body.as_ref()).ok_or_else(|| request::body_undeclared(what))?;
    let media = data.media.as_deref();
    let (sent, mut form) = content_media(declared, media)?;
    // A media type the client's parser cannot read, such as `application/x*y`, which RFC
    // 9110 admits, is this implementation's limit.
    let parsed = request_media(sent)?;
    let multipart = parsed.is("multipart", "form-data");
    if !multipart {
        names.none(message!(
            "the request body is sent as {}, and only multipart/form-data carries a file name",
            sent
        ))?;
    }
    // Under 3.2 the type of the body's value decides whether its parts are a list (OA32-042).
    let list = form.unnamed
        || form.openapi32 && multipart && body.view().kind() == openbindings::JsonKind::Array;
    if !(form.openapi32 && parsed.kind() == "multipart") {
        no_part_headers(
            headers,
            message!("the request body is sent as {}, which has no parts", sent),
        )?;
    }
    if !list
        && body.view().kind() != openbindings::JsonKind::Object
        && let Some((_, sentence, remedy)) =
            declared.non_object_form_choice(media, profile.body_required, || body_place(at, ""))
    {
        return Err(classified(
            "body-unsendable",
            sentence,
            crate::RefusalClass::CannotBeSent,
            remedy,
        ));
    }
    if !list
        && (multipart || parsed.row() == crate::media::Row::Form)
        && let Some((sentence, remedy)) = crate::form::malformed_content_type(form, multipart)
    {
        return Err(classified(
            "body-unsendable",
            sentence,
            crate::RefusalClass::Unusable,
            remedy,
        ));
    }
    if let Some(parts) = data.part_media {
        crate::form::check_choices(form, multipart || form.unnamed, parts)?;
        form.part_media = Some(parts);
        // When the fallback writer is needed, it must frame the selected spelling.
        form.adapter_framed |= parts.members().is_some_and(|mut parts| {
            parts.any(|part| {
                part.name
                    .as_str()
                    .is_some_and(|name| form.takes_choice(&name, multipart))
            })
        });
    }
    // Keep invalid declaration sites distinct from unsupported dialects.
    if let Some(issue) = form.schema_issue.filter(|issue| {
        matches!(
            issue.reason,
            crate::pull::BODY_DIALECT | crate::pull::UNSUPPORTED_DIALECT
        )
    }) && (parsed.row() == crate::media::Row::Form || parsed.is("multipart", "form-data"))
    {
        return Err(refused_because(
            issue.reason,
            issue.message.clone(),
            issue.remedy.clone(),
        ));
    }
    if multipart {
        crate::form::check_file_names(names, body.view(), form)?;
        form.file_names = Some(names);
    }
    // A string or member name holding an unpaired surrogate cannot be sent under any media
    // type (OA31-053), whatever the media's own serializer would do with it.
    if !request::decodes(body.view()) {
        return Err(classified(
            "body-unsendable",
            unsendable_message(
                sent,
                at,
                &crate::content::Unsendable::body(request::SURROGATE),
            ),
            crate::RefusalClass::CannotBeSent,
            body_remedy(at, &crate::content::Unsendable::body(request::SURROGATE)),
        ));
    }
    // A binary-backed string is canonical Base64, ASCII text, which neither advice below
    // concerns; reading it as text would build that Base64 whatever its size. Nor does either
    // concern a sequence, whose value is an array.
    let sequence =
        profile.kind == Kind::OpenApi32 && crate::sequence::Framing::of(&parsed).is_some();
    let unadvised = body.view().native_octets().is_some() || sequence;
    let header_allows = |media: &str| {
        profile
            .content_type
            .as_ref()
            .is_none_or(|header| header.permits_text_advice(*content_type, media))
    };
    let unsendable = |why: crate::content::Unsendable| {
        let mut remedy = body_remedy(at, &why);
        let mut message = unsendable_message(sent, at, &why);
        // No change to a string can satisfy a charset OA31-074 excludes.
        // Keep an earlier size or shape refusal and 3.2 framing separate.
        if !sequence
            && why.reason.class == Some(crate::RefusalClass::Excluded)
            && parsed.charset_unsendable()
        {
            remedy = Remedy::ruled_limit("OA31-074").stated();
            if let Some(media) = declared.utf8_alternative(&parsed)
                && header_allows(&media)
            {
                remedy = Remedy::binding_data("/media").stated();
                message.push(&message!(
                    " The declaration permits {:?}. Set the binding's media to that type to select UTF-8.",
                    media
                ));
            }
        } else if !unadvised
            && body
                .view()
                .as_str()
                .is_some_and(|text| !text.is_ascii() && text.len() <= limits.body_bytes)
            && !crate::content::unlabelled_utf8(&parsed)
            && let Some(media) = declared.utf8_text(data.media.as_deref(), &parsed)
            && header_allows(&media)
        {
            remedy = Remedy::binding_data("/media").stated();
            message.push(&message!(
                " Set the binding's media to {:?} to send this text.",
                media
            ));
        }
        if parsed.row() == crate::media::Row::Text
            && !unadvised
            && body.view().as_str().is_none()
            && let Some(request) = invocation
            && let Some(binding) = request.interface.binding(&request.binding)
            && let Some((advice, action)) =
                text_body_repair(&binding, data, declared, limits.reference_steps)
        {
            message.push(&advice);
            remedy = action;
        }
        classified("body-unsendable", message, why.reason.class, remedy)
    };
    let mut maker = crate::form::lists::Maker::new(body.view(), headers, document, limits);
    if list {
        let parts = maker.list(form).map_err(unsendable)?;
        maker.finish().map_err(unsendable)?;
        maker.totals.text(sent.len());
        return Ok((Cow::Borrowed(sent), Sent::List(parts), maker.totals));
    }
    if (multipart || parsed.row() == crate::media::Row::Form)
        && let Some(fields) = crate::form::logical_fields(
            body.view(),
            form,
            limits,
            multipart,
            profile.kind == Kind::OpenApi32,
            data.array_format,
        )
        .map_err(unsendable)?
    {
        let mut nested = crate::form::lists::Nested::new();
        for (name, value) in fields.iter().filter(|_| form.openapi32) {
            let parts = (maker.member(name, value, form, multipart))
                .map_err(|why| unsendable(crate::content::Unsendable::member(name, why)))?;
            nested.extend(parts.map(|parts| (name.clone(), parts)));
        }
        maker.finish().map_err(unsendable)?;
        // The headers of nested parts count beside the values that hold them.
        let mut totals = maker.totals;
        totals.text(sent.len());
        for (name, value) in &fields {
            totals.text(name.len());
            totals.value(value);
        }
        return Ok((Cow::Borrowed(sent), Sent::Fields(fields, nested), totals));
    }
    let content = if profile.kind == Kind::OpenApi32 && parsed.is("application", "linkset") {
        let text = crate::linkset::write(
            body.view(),
            limits.body_bytes,
            ("limits.body_bytes", limits.body_bytes),
        )
        .map_err(|why| unsendable(crate::content::Unsendable::body(why)))?;
        Content::Written(text.into_bytes())
    } else {
        crate::content::content(sent, body.view(), form, limits).map_err(unsendable)?
    };
    let sent = match &content {
        Content::Labelled(_) => Cow::Owned(format!("{sent}; charset=utf-8")),
        Content::FramedMultipart(_, boundary) => Cow::Owned(format!("{sent}; boundary={boundary}")),
        _ => Cow::Borrowed(sent),
    };
    let mut totals = request::Totals::default();
    totals.text(sent.len());
    let content = match content {
        Content::Json => {
            // The admitted body's own JSON, owned by this statement alone: compact for a
            // native value, the exact token for a parsed one. The client copies what it takes.
            let value = exact_request_json(&body.view().export_json(), limits)
                .map_err(|why| unsendable(crate::content::Unsendable::body(why)))?;
            totals.value(&value);
            Sent::Json(value)
        }
        Content::Octets(octets) => Sent::Octets(octets),
        Content::Written(octets)
        | Content::Labelled(octets)
        | Content::FramedMultipart(octets, _) => Sent::Written(octets),
        Content::Multipart(fields) => {
            for field in &fields {
                totals.text(field.name.len());
                match &field.content {
                    crate::form::FieldContent::Parts { parts, .. } => {
                        for part in parts {
                            if let crate::form::Payload::Value(value) = &part.payload {
                                totals.value(value);
                            }
                        }
                    }
                    crate::form::FieldContent::Styled(value) => totals.value(value),
                    crate::form::FieldContent::FramedStyle(_) => {
                        unreachable!("composed bodies are already framed")
                    }
                }
            }
            Sent::Multipart(fields)
        }
    };
    Ok((sent, content, totals))
}

/// Explain how to change representation when the held operation rules out string input.
fn text_body_repair(
    binding: &openbindings::Binding,
    data: &BindingData<'_>,
    declared: &crate::media::RequestMedia,
    reference_steps: usize,
) -> Option<(Message, Remedy)> {
    // This optional repair can name only an authored consumer input. A
    // referenced operation keeps its own schema scope and edit location.
    let document = binding.document().document().value();
    let operation = binding.operation_key();
    let schema = document.get("operations")?.get(&operation)?.get("input")?;
    let input = local_body_schema(schema, document, reference_steps);
    let member = match data.input {
        Some(map) => match crate::binding::Slot::read(map.get("body")?, true)? {
            crate::binding::Slot::Member(name) => name,
            _ => return None,
        },
        None => Cow::Borrowed("body"),
    };
    let body = local_body_schema(
        input.get("properties")?.get(&member)?,
        document,
        reference_steps,
    );
    let excludes_string = body.get("type").is_some_and(|types| {
        types.as_str().is_some_and(|kind| kind != "string")
            || types.elements().is_some_and(|mut types| {
                types.all(|kind| kind.as_str().is_some_and(|kind| kind != "string"))
            })
    }) || body
        .get("const")
        .is_some_and(|value| value.kind() != openbindings::JsonKind::String)
        || body
            .get("enum")
            .and_then(openbindings::JsonRef::elements)
            .is_some_and(|mut values| {
                values.all(|value| value.kind() != openbindings::JsonKind::String)
            });
    if !excludes_string {
        return None;
    }
    Some(match declared.usable_media(Some(crate::media::Row::Json)) {
        Some(media) => (
            message!(
                " Set the binding's media to {:?} to send the value as JSON.",
                media
            ),
            Remedy::binding_data("/media").stated(),
        ),
        None => (
            " The operation's input schema excludes a string here.".into(),
            Remedy::obi_document(format!(
                "/operations/{}/input",
                request::pointer_token(&operation)
            )),
        ),
    })
}

/// Follow the document-local schema references used by pull to name a held body.
fn local_body_schema<'a>(
    mut schema: openbindings::JsonRef<'a>,
    document: &'a JsonValue,
    reference_steps: usize,
) -> openbindings::JsonRef<'a> {
    let mut seen = std::collections::BTreeSet::<Cow<'a, str>>::new();
    for _ in 0..reference_steps {
        if schema.get("$id").is_some()
            || schema.get("$schema").is_some()
            || !schema.members().is_some_and(|members| members.len() == 1)
        {
            break;
        }
        let Some(reference) = schema.get("$ref").and_then(openbindings::JsonRef::as_str) else {
            break;
        };
        if !reference.starts_with('#') || seen.contains(&reference) {
            break;
        }
        let Some(target) = fluent_uri::UriRef::parse(&*reference)
            .ok()
            .and_then(|uri| uri.fragment()?.decode().to_string().ok())
            .filter(|pointer| pointer.starts_with("/schemas/"))
            .and_then(|pointer| document.at(&pointer))
        else {
            break;
        };
        seen.insert(reference);
        schema = target;
    }
    schema
}

/// Refuse the headers of a part where nothing sent has one, for `why`.
fn no_part_headers(
    headers: &request::PartHeaders<'_>,
    why: impl Into<Message>,
) -> Result<(), Stop> {
    let Some(header) = headers.given.first() else {
        return Ok(());
    };
    Err(classified(
        "body-unsendable",
        message!(
            "The headers given for the part at {:?} cannot be sent: {} (OA32-043).",
            &*header.at,
            why.into()
        ),
        crate::RefusalClass::CannotBeSent,
        header.remedy.clone(),
    ))
}

fn request_media(sent: &str) -> Result<crate::media::Media, Stop> {
    crate::media::Media::parse(sent)
        .filter(crate::media::Media::client_reads)
        .ok_or_else(|| {
            refused_because(
                "request-media-unimplemented",
                message!(
                    "This implementation cannot write the request media type {:?}.",
                    sent
                ),
                Remedy::binding_data("/media"),
            )
        })
}

fn exact_request_json(
    text: &str,
    limits: &dynamic_openapi_client::Limits,
) -> Result<Value, crate::content::ValueProblem> {
    Value::parse(text, limits.clone()).map_err(|diagnostic| {
        if diagnostic.code() == dynamic_openapi_client::diagnostics::Code::Limit {
            crate::content::ValueProblem::json_limit(&diagnostic, limits)
        } else {
            message!("it is malformed JSON: {}", &diagnostic).into()
        }
    })
}

/// The body's place, or its `member`'s: in the input value, or in the binding's constant body.
fn body_place(at: Option<&str>, member: &str) -> Remedy {
    match at {
        Some(at) => Remedy::input(format!("{at}{member}")),
        None => Remedy::binding_data(format!("/input/body/const{member}")),
    }
}

fn body_remedy(at: Option<&str>, why: &crate::content::Unsendable) -> Remedy {
    use crate::content::BodySubject;
    if let Some(remedy) = why.reason.remedy.as_deref()
        && !remedy.target().is_empty()
    {
        return remedy.clone();
    }
    if let Some(setting) = why.reason.limit {
        return Remedy::implementation_limit(setting);
    }
    let member = match &why.subject {
        BodySubject::Member(name) => format!("/{}", request::pointer_token(name)),
        _ => String::new(),
    };
    let remedy = body_place(at, &member);
    if why.reason.remedy.as_deref().is_some_and(Remedy::is_stated) {
        remedy.stated()
    } else {
        remedy
    }
}

/// What a `body-unsendable` refusal says: where the body, or the body member that caused it,
/// is in the input value, or that it is the binding's literal, then the media type it cannot
/// be sent as and why. A pointer names where a value is, never the value.
fn unsendable_message(sent: &str, at: Option<&str>, why: &crate::content::Unsendable) -> Message {
    use crate::content::BodySubject;
    let member = match &why.subject {
        BodySubject::Member(name) => Some(format!("/{}", request::pointer_token(name))),
        _ => None,
    };
    let what = match (at, &member) {
        (Some(at), Some(member)) => message!("The body member at {:?}", format!("{at}{member}")),
        (Some(""), None) => "The body from the input's other members".into(),
        (Some(at), None) => message!("The body at {:?}", at),
        (None, Some(member)) => {
            message!("The member at {:?} of the binding's literal body", member)
        }
        (None, None) => "The binding's literal body".into(),
    };
    let mut message = message!(
        "{} cannot be sent as {}{}{}",
        what,
        sent,
        Message::from(if why.reason.message.starts_with("The ") {
            ". "
        } else {
            ": "
        }),
        why.reason.message
    );
    if !why.reason.message.ends_with('.') {
        message.push_str(".");
    }
    message
}

/// What every call of a binding meets at step 3, whatever its input: its member map's
/// constants checked and serialized as a call checks them, a constant body's content,
/// and the client's totals over
/// the constants and the `Accept` line, which every call holds. The query names the
/// constants emit, which a credential cannot share, are returned with those totals.
pub(crate) fn constant_defects<'d>(
    data: &BindingData<'d>,
    p: &analysis::Prepared,
    profile: &analysis::Profile,
    options: &crate::Options,
    control: &CancellationToken,
) -> Result<(security::SuppliedFields, request::Totals), Stop> {
    let (emitted, mut totals) = match data.input {
        Some(map) => {
            let constants = request::mapped(map, None, &options.limits)?;
            let mut totals = request::constants(
                &constants,
                profile,
                data.query_encoded,
                &options.limits,
                control,
            )?;
            if let Some(body) = constants.given_body()?
                && !crate::binding::headers_from_input(map)
            {
                let sent = content(&body, &p.document, profile, data, &options.limits, None)?;
                totals.add(sent.2);
            }
            (
                request::emitted(Some(&constants), false, profile, &data.path)?,
                totals,
            )
        }
        None => (
            request::emitted(None, false, profile, &data.path)?,
            request::Totals::default(),
        ),
    };
    let accept = p
        .selected_unit(&data.path, &data.method, data.additional)
        .map(|(_, unit)| acceptance(&unit.operation, profile, data))
        .transpose()?
        .flatten();
    if let Some(accept) = &accept {
        totals.text("Accept".len().saturating_add(accept.value().len()));
    }
    totals.check(&options.limits)?;
    Ok((emitted, totals))
}

/// A missing credential or server choice cannot change an invalid parameter.
fn input_refusal(error: &crate::Diagnostic, server_chosen: bool) -> bool {
    use crate::diagnostics::{Code, DiagnosticContext, DiagnosticReason};
    match error.context() {
        Some(
            DiagnosticContext::Parameter { .. }
            | DiagnosticContext::FormField { .. }
            | DiagnosticContext::Part { .. }
            | DiagnosticContext::Body,
        ) => {
            matches!(error.code(), Code::UnsupportedValue | Code::InvalidHeader)
        }
        Some(DiagnosticContext::PreparedRequest) if error.code() == Code::InvalidDestination => {
            server_chosen || !matches!(error.reason(), Some(DiagnosticReason::ConcretePath { .. }))
        }
        _ => false,
    }
}

/// [`unbuildable`] for a call's own request. A 3.2 form, in the body or the query string, is
/// not told to set an `arrayFormat` entry with which its binding would be unusable.
fn unpreparable(
    diagnostic: &dynamic_openapi_client::Diagnostic,
    native: &request::Native<'_>,
    data: &BindingData<'_>,
    profile: &analysis::Profile,
) -> Stop {
    use crate::diagnostics::{DiagnosticContext, DiagnosticReason};
    // The client can ask for a media choice on a field it constructed
    // from a credential, even when the binding already made the choice.
    if profile.kind == Kind::OpenApi32
        && let Some(credential) = diagnostic.query_form_credential()
        && diagnostic.code() == crate::diagnostics::Code::AmbiguousSelection
        && let Some(DiagnosticReason::Form(
            dynamic_openapi_client::form::FormReason::PartMediaRequired,
        )) = diagnostic.reason()
        && let Some(DiagnosticContext::FormField {
            name, item: None, ..
        }) = diagnostic.context()
    {
        if data
            .query_part_media
            .and_then(|parts| parts.get(name))
            .is_none()
            && profile
                .whole_query
                .as_ref()
                .is_some_and(|form| form.same_string_writer(name, false))
        {
            return crate::form::unsupported_query_list(
                name,
                credential
                    || native
                        .query_field(name)
                        .is_some_and(|v| v.kind() == openbindings::JsonKind::String),
            );
        }
        if credential {
            return crate::form::query_key_media_required(name, data.query_part_media);
        }
    }
    // The client rejects a non-UTF-8 charset before reaching the
    // JSON writer. JSON is always UTF-8 under OA31-073, including text/json.
    if profile.kind == Kind::OpenApi32
        && diagnostic.query_form_credential() == Some(false)
        && diagnostic.code() == crate::diagnostics::Code::UnsupportedMedia
        && let Some(DiagnosticReason::Form(
            dynamic_openapi_client::form::FormReason::UnsupportedCoding,
        )) = diagnostic.reason()
        && let Some(DiagnosticContext::FormField {
            name, item: None, ..
        }) = diagnostic.context()
        && let Some(media) =
            crate::binding::part_choice(data.query_part_media, name).and_then(|c| c.media())
        && crate::media::Media::parse(&media)
            .is_some_and(|m| m.json() && m.parameter("charset").is_some_and(|c| c != "utf-8"))
    {
        return crate::stop::classified(
            "request-unbuildable",
            message!(
                "This client cannot encode whole-query member {:?} under the selected JSON media type with this charset parameter.",
                name
            ),
            crate::RefusalClass::NotSupported,
            crate::Remedy::implementation("whole-query field encoding"),
        );
    }
    // StructuredMultipart also covers nested forms and coded parts. It only
    // identifies this exclusion with the declaration and the supplied field.
    if profile.kind == Kind::OpenApi32
        && diagnostic.query_form_credential() == Some(false)
        && diagnostic.code() == crate::diagnostics::Code::UnsupportedMedia
        && let Some(DiagnosticReason::Form(
            dynamic_openapi_client::form::FormReason::StructuredMultipart,
        )) = diagnostic.reason()
        && let Some(DiagnosticContext::FormField { name, item, .. }) = diagnostic.context()
    {
        if item.is_none()
            && let Some(at) = diagnostic.location()
            && data
                .query_part_media
                .and_then(|parts| parts.get(name))
                .is_none()
            && native
                .query_field(name)
                .is_some_and(|v| v.kind() == openbindings::JsonKind::Object)
            && profile
                .whole_query
                .as_ref()
                .is_some_and(|query| query.multipart_object(name, at))
        {
            return classified(
                "body-unsendable",
                message!(
                    "The whole-query member {:?} cannot be sent: a URL-encoded field cannot declare a multipart boundary (OA32-030).",
                    name
                ),
                crate::RefusalClass::Excluded,
                Remedy::ruled_limit("OA32-026"),
            );
        }
        // The client can also report this for a URL form inside another
        // nested URL form. No multipart content need be present, and a
        // different implementation cannot remove a limit of the kind.
        return classified(
            "body-unsendable",
            message!(
                "This client cannot encode the whole-query member {:?}. Check the field encoding and nesting against OA32-030.",
                name
            ),
            None,
            Remedy::implementation("whole-query field encoding").stated(),
        );
    }
    // OA30-017 reads no `anyOf` or `oneOf` for a type, and the client does.
    if profile.kind == Kind::OpenApi30
        && let Some(DiagnosticContext::FormField { name, .. }) = diagnostic.context()
        && let Some(DiagnosticReason::Schema(
            dynamic_openapi_client::schema::SchemaReason::ConflictingFacts,
        )) = diagnostic.reason()
    {
        return classified(
            "body-unsendable",
            message!(
                "The schemas of the form member {:?} have no type in common, and this client writes no encoded part without a contentType for them.",
                name
            ),
            crate::RefusalClass::NotSupported,
            Remedy::implementation("encoded parts whose schemas have no type in common"),
        );
    }
    unbuildable_where(diagnostic, native, &data.path, |location, field| {
        profile.kind != Kind::OpenApi32
            || location == "query"
            || admits_brackets(data, profile, location, field)
    })
}

/// Whether the declared shapes of this field allow a `brackets` entry, by the check a call
/// makes of its binding's own entries. It does not say that the entry would carry a value.
fn admits_brackets(
    data: &BindingData<'_>,
    profile: &analysis::Profile,
    location: &str,
    field: &str,
) -> bool {
    // The check reads only the media type and the entries.
    let mut trial = serde_json_compat::json!({
        "path": "/",
        "method": "get",
        "arrayFormat": {location: {field: "brackets"}}
    });
    if let Some(media) = &data.media {
        trial["media"] = serde_json_compat::Value::from(&**media);
    }
    let Ok(trial) = JsonValue::parse(trial.to_string()) else {
        return false;
    };
    let Ok(trial) = BindingData::read(trial.view()) else {
        return false;
    };
    // A problem elsewhere is another field's missing entry.
    let entry = format!("/arrayFormat/{location}/{}", request::pointer_token(field));
    crate::formats::problem(&trial, profile).is_none_or(|(_, remedy)| remedy.target() != entry)
}

/// The refusal of a request the client cannot build from what it was given, saying what
/// the client reports and the setting that would admit it, when one would. It names no value.
fn unbuildable(
    diagnostic: &dynamic_openapi_client::Diagnostic,
    native: &request::Native<'_>,
    path: &str,
) -> Stop {
    unbuildable_where(diagnostic, native, path, |_, _| true)
}

/// [`unbuildable`], stating a `brackets` entry only for a location and field that `admits` it.
fn unbuildable_where(
    diagnostic: &dynamic_openapi_client::Diagnostic,
    native: &request::Native<'_>,
    path: &str,
    admits: impl FnOnce(&str, &str) -> bool,
) -> Stop {
    use crate::RefusalClass::*;
    use crate::diagnostics::{Code, DiagnosticContext as At, DiagnosticReason as Why};
    use dynamic_openapi_client::{ParameterLocation, form::FormReason, schema::SchemaReason};
    let code = diagnostic.code();
    let declared = || {
        let at = diagnostic.location().map(|at| at.pointer.clone());
        Remedy::description(at.unwrap_or_default())
    };
    let query = diagnostic.query_form_credential();
    // The parts of an array body are named by their index.
    let array = (native.body.as_ref())
        .is_some_and(|body| body.view().kind() == openbindings::JsonKind::Array);
    let position = match diagnostic.context() {
        Some(At::Part { index }) => Some(*index),
        Some(At::FormField { index, .. }) if array && query.is_none() => Some(*index),
        _ => None,
    };
    let given = |name: &str, item: Option<usize>| {
        let item = item.map_or(String::new(), |item| format!("/{item}"));
        let member = match position {
            Some(index) => format!("/{index}"),
            None => format!("/{}{item}", request::pointer_token(name)),
        };
        match query {
            Some(true) => Remedy::context("/credentials"),
            Some(false) => native
                .parameter_remedy("querystring", None)
                .member(&member[1..]),
            None => body_place(native.body_at.as_deref(), &member),
        }
    };
    // What the client reports, without the count of the sources it has read. That number differs
    // between a preflight and a call. So do the three reasons that hold a source, which are left
    // out.
    let cause = || {
        let mut cause = crate::Diagnostic::new(code).to_string();
        match diagnostic.reason() {
            None
            | Some(
                Why::IdentityCollision { .. }
                | Why::FormBranchConflict { .. }
                | Why::Schema(SchemaReason::ContextConflict { .. }),
            ) => {}
            Some(reason) => cause.push_str(&format!(": {reason:?}")),
        }
        cause
    };
    // The caller cannot change a form member the binding gives as a constant.
    let constant = |name: &str, item: Option<usize>| {
        given(name, item).kind() == Remedy::binding_data("").kind()
    };
    match (diagnostic.context(), diagnostic.reason()) {
        (_, Some(Why::ConcretePath { template, concrete })) => refused_because(
            "path-concrete-collision",
            message!(
                "The binding's path {:?} expands to the Paths key {:?}, which matches first (OA31-092).",
                template,
                concrete
            ),
            native.parameter_remedy("path", None),
        ),
        (_, Some(Why::Form(FormReason::ConflictingEncodings))) => classified(
            "request-unbuildable",
            "The form declares both named and positional Encoding Objects (OA32-026).".into(),
            Unusable,
            declared(),
        ),
        (Some(At::FormField { .. }), Some(Why::Schema(SchemaReason::OpaqueDialect))) => {
            refused_because(
                crate::pull::UNSUPPORTED_DIALECT,
                "This implementation cannot inspect the effective form schema dialect.".into(),
                declared(),
            )
        }
        (Some(At::FormField { .. }), Some(Why::Schema(SchemaReason::InvalidDialectSite))) => {
            refused_because(
                crate::pull::BODY_DIALECT,
                crate::form_schema::dialect_message(
                    &diagnostic
                        .location()
                        .map(|at| at.pointer.clone())
                        .unwrap_or_default(),
                ),
                declared(),
            )
        }
        (Some(At::FormField { name, .. }), Some(Why::Form(FormReason::PartMediaRequired))) => {
            let (message, remedy) = if query.is_some() {
                crate::form::query_part_media_required(name)
            } else {
                crate::form::part_media_required(name)
            };
            classified("body-unsendable", message, CannotBeSent, remedy)
        }
        (Some(At::Part { index }), Some(Why::Limit { maximum, .. }))
            if let Some(setting) = crate::diagnostic::client_limit(diagnostic) =>
        {
            classified(
                "body-unsendable",
                message!(
                    "Part {} cannot be sent: it passes the client's {}, {}.",
                    *index,
                    Message::from(setting),
                    *maximum
                ),
                NotSupported,
                Remedy::implementation_limit(setting),
            )
        }
        // The client alone sees multipart content under a coding, or as a field of a nested form.
        (
            Some(at @ (At::Part { .. } | At::FormField { .. })),
            Some(Why::Form(FormReason::StructuredMultipart)),
        ) => {
            let coded = "holds multipart content that is encoded or lies in a form, which this client does not write (OA31-084, OA32-030).";
            let message = match at {
                At::FormField { name, .. } => {
                    message!("The form member {:?} {}", name, Message::from(coded))
                }
                _ => message!("Part {} {}", position.unwrap_or(0), Message::from(coded)),
            };
            classified(
                "body-unsendable",
                message,
                NotSupported,
                Remedy::implementation("multipart content that is encoded or lies in a form"),
            )
        }
        // The client says no more than that a value does not fit. A string that does not is no
        // Base64.
        (
            Some(at @ (At::Part { .. } | At::FormField { .. })),
            Some(Why::Form(FormReason::ValueShape)),
        ) if let Some(index) = position => {
            let value = (native.body.as_ref())
                .and_then(|body| body.view().elements()?.nth(index))
                .and_then(|item| match at {
                    At::FormField { .. } => Some(item.members()?.next()?.value),
                    _ => Some(item),
                });
            let why = match value.map(|value| value.kind()) {
                Some(openbindings::JsonKind::String) => {
                    "this media type sends the octets a string in canonical Base64 encodes, and the value is not one"
                }
                _ => {
                    "its value does not fit its media type. Text takes a string, a number or a boolean, and a type that is neither text nor JSON sends the octets a string in canonical Base64 encodes"
                }
            };
            classified(
                "body-unsendable",
                message!(
                    "Part {} cannot be sent: {} (OA32-042, OA31-073, OA31-084).",
                    index,
                    Message::from(why)
                ),
                CannotBeSent,
                given("", None),
            )
        }
        (Some(At::Part { index }), Some(Why::Form(reason)))
            if let Some((why, class)) = part_refusal(*reason) =>
        {
            let remedy = match class {
                CannotBeSent => given("", None),
                _ => declared(),
            };
            classified(
                "body-unsendable",
                message!("Part {} {}", *index, Message::from(why)),
                class,
                remedy,
            )
        }
        (Some(At::FormField { name, .. }), Some(Why::Schema(SchemaReason::ConflictingFacts))) => {
            classified(
                "body-unsendable",
                message!(
                    "The schemas of the form member {:?} declare conflicting serializations (OA32-020).",
                    name
                ),
                Unusable,
                declared(),
            )
        }
        (Some(At::FormField { name, .. }), Some(Why::Limit { maximum, .. }))
            if let Some(setting) = crate::diagnostic::client_limit(diagnostic) =>
        {
            classified(
                "body-unsendable",
                message!(
                    "The form member {:?} cannot be sent: it passes the client's {}, {}.",
                    name,
                    Message::from(setting),
                    *maximum
                ),
                NotSupported,
                Remedy::implementation_limit(setting),
            )
        }
        (Some(At::FormField { name, .. }), Some(Why::Form(FormReason::PropertyPattern))) => {
            let (why, class, remedy) = if diagnostic.code() == Code::InvalidDeclaration {
                ("cannot be evaluated (OA32-020).", CannotBeSent, declared())
            } else {
                let remedy = Remedy::implementation("lookarounds and backreferences in patterns");
                (
                    "needs a lookaround or a backreference.",
                    NotSupported,
                    remedy,
                )
            };
            classified(
                "body-unsendable",
                message!(
                    "A pattern needed to read the form member {:?} {}",
                    name,
                    Message::from(why)
                ),
                class,
                remedy,
            )
        }
        (
            Some(At::FormField { name, item, .. }),
            Some(
                why @ (Why::Form(
                    FormReason::ValueShape | FormReason::ItemPair | FormReason::TypeIntersection,
                )
                | Why::UnsupportedStyleValue),
            ),
        ) => {
            let cause = match why {
                Why::UnsupportedStyleValue => {
                    "cannot be written in its style and array format (OA31-059)."
                }
                Why::Form(FormReason::ItemPair) => {
                    "has an array item that does not make one pair under its name (OA32-030)."
                }
                Why::Form(FormReason::TypeIntersection) => {
                    "has schemas with no type in common (OA32-020)."
                }
                _ => "has a value its declared representation cannot carry (OA31-084, OA30-019).",
            };
            classified(
                "body-unsendable",
                message!("The form member {:?} {}", name, Message::from(cause)),
                CannotBeSent,
                given(name, *item),
            )
        }
        (
            Some(At::FormField { name, item, .. }),
            Some(Why::Form(FormReason::UnsupportedCoding)),
        ) if diagnostic.code() == Code::UnsupportedValue => classified(
            "body-unsendable",
            message!(
                "The form member {:?} holds non-ASCII text, which its media type cannot carry (OA31-074).",
                name
            ),
            CannotBeSent,
            given(name, *item),
        ),
        (Some(At::FormField { name, item, .. }), Some(Why::AmbiguousStyleDelimiter))
            if constant(name, *item) =>
        {
            classified(
                "body-unsendable",
                message!(
                    "The form member {:?} has a name or value that holds a delimiter of its style (OA31-067).",
                    name
                ),
                CannotBeSent,
                given(name, *item),
            )
        }
        (_, Some(Why::Form(FormReason::EmptyMultipart))) => classified(
            "body-unsendable",
            "The supplied multipart form yields no parts (OA31-082).".into(),
            CannotBeSent,
            body_place(native.body_at.as_deref(), ""),
        ),
        (
            Some(At::Parameter {
                location: ParameterLocation::Query,
                name,
                ..
            }),
            Some(Why::UnsupportedStyleValue),
        ) => request::value_problem(
            "query",
            name,
            "an item or member cannot be written in its style and array format (OA31-059)".into(),
            native.parameter_remedy("query", Some(name)),
        ),
        (Some(At::Parameter { name, .. }), Some(Why::UnsupportedContentCoding)) => {
            request::value_problem(
                "header",
                name,
                "text, JSON and form content is sent only as gzip or identity (OA31-104)".into(),
                native.parameter_remedy("header", Some(name)),
            )
        }
        (Some(At::PreparedRequest), None) if code == Code::InvalidDestination => refused_because(
            "path-dot-segment",
            message!(
                "The path {:?} expands to a path with a . or .. segment, which would be removed (OA31-068).",
                path
            ),
            native.parameter_remedy("path", None),
        ),
        (
            Some(At::Parameter {
                location: ParameterLocation::Path,
                name,
                ..
            }),
            Some(Why::AmbiguousStyleDelimiter),
        ) => request::value_problem(
            "path",
            name,
            "an item or member holds ., the delimiter of the label style (OA31-067)".into(),
            native.parameter_remedy("path", Some(name)),
        ),
        (_, Some(Why::ConflictingCredentials { first, second })) => {
            security::credential_collision(first, second)
        }
        (context, Some(Why::ArrayFormatRequired { field })) => {
            let location = match context {
                Some(At::Parameter {
                    location: ParameterLocation::QueryString,
                    ..
                }) => "querystring",
                Some(At::Parameter { .. }) => "query",
                _ if query.is_some() => "querystring",
                _ => "body",
            };
            if admits(location, field) {
                let brackets = dynamic_openapi_client::ArrayFormat::Brackets;
                let (message, remedy) = crate::formats::missing(location, field, brackets);
                refused_because("array-format-required", message, remedy)
            } else {
                // No entry may be set, so the value is refused as any other its style cannot write.
                let remedy = match context {
                    Some(At::FormField { item, .. }) => given(field, *item),
                    _ if location == "querystring" && query.is_none() => native
                        .parameter_remedy("querystring", None)
                        .member(&request::pointer_token(field)),
                    _ => given(field, None),
                };
                classified(
                    "body-unsendable",
                    message!(
                        "The form member {:?} cannot be written in its style and array format (OA31-059).",
                        field
                    ),
                    CannotBeSent,
                    remedy,
                )
            }
        }
        (Some(At::FormField { name, item, .. }), reason) if constant(name, *item) => {
            // Only a fault in the value is one of the constant.
            let remedy = match crate::diagnostic::preparation_remedy(diagnostic) {
                remedy if remedy.kind() == "input" => given(name, *item),
                remedy => remedy,
            };
            let message = if code == Code::MissingReference {
                message!(
                    "The description of the form member {:?} holds a reference that does not resolve.",
                    name
                )
            } else {
                message!(
                    "Request preparation stopped at the form member {:?}: {}.",
                    name,
                    cause()
                )
            };
            let class = unbuildable_class(code, reason);
            classified("request-unbuildable", message, class, remedy)
        }
        (context, reason) => {
            let cookie = matches!(
                context,
                Some(At::Parameter {
                    location: ParameterLocation::Cookie,
                    ..
                })
            );
            let class = if cookie && code == Code::InvalidHeader {
                Some(CannotBeSent)
            } else {
                unbuildable_class(code, reason)
            };
            let remedy = match context {
                Some(At::Parameter { location, name, .. })
                    if class == Some(CannotBeSent) || code == Code::UnsupportedValue =>
                {
                    native.parameter_remedy(place(*location), Some(name))
                }
                _ if query.is_some() && code != Code::Limit => {
                    native.parameter_remedy("querystring", None)
                }
                _ => crate::diagnostic::preparation_remedy(diagnostic),
            };
            match context {
                Some(At::Parameter { location, name, .. })
                    if (native.parameter_remedy(place(*location), Some(name))).kind()
                        == Remedy::binding_data("").kind() =>
                {
                    let message = message!(
                        "Request preparation stopped at the {} parameter {:?}: {}.",
                        Message::from(place(*location)),
                        name,
                        cause()
                    );
                    classified("request-unbuildable", message, class, remedy)
                }
                _ => unbuildable_refusal(diagnostic, class, remedy),
            }
        }
    }
}

/// What the client's reason says of a part without a name, and its class.
fn part_refusal(
    reason: dynamic_openapi_client::form::FormReason,
) -> Option<(&'static str, crate::RefusalClass)> {
    use crate::RefusalClass::*;
    use dynamic_openapi_client::form::FormReason;
    Some(match reason {
        FormReason::TypeIntersection => (
            "has schemas with no type in common (OA32-020).",
            CannotBeSent,
        ),
        FormReason::PartMediaRequired => (
            "has no one media type, so the binding's partMedia must choose it (OA31-078).",
            CannotBeSent,
        ),
        FormReason::EmptyMultipart => (
            "holds multipart content without a part (OA32-042).",
            CannotBeSent,
        ),
        _ => return None,
    })
}

fn unbuildable_refusal(
    diagnostic: &dynamic_openapi_client::Diagnostic,
    class: Option<crate::RefusalClass>,
    remedy: Remedy,
) -> Stop {
    let message = message!("Request preparation stopped: {}.", diagnostic);
    classified("request-unbuildable", message, class, remedy)
}

fn unbuildable_class(
    code: crate::diagnostics::Code,
    reason: Option<&crate::diagnostics::DiagnosticReason>,
) -> Option<crate::RefusalClass> {
    use crate::RefusalClass::*;
    use crate::diagnostics::{Code, DiagnosticReason as Why};
    use dynamic_openapi_client::form::FormReason;
    match (code, reason) {
        (_, Some(Why::Limit { .. })) => Some(NotSupported),
        (_, Some(Why::UnsupportedStyleCombination)) => Some(Excluded),
        (_, Some(Why::Form(FormReason::PartMediaRequired))) => Some(CannotBeSent),
        (Code::InvalidDeclaration, Some(Why::Form(FormReason::UnsupportedCoding))) => {
            Some(Unusable)
        }
        (_, Some(Why::Form(FormReason::PartMediaMismatch))) => Some(Unusable),
        (
            _,
            Some(
                Why::Form(
                    FormReason::EmptyMultipart
                    | FormReason::DuplicateField
                    | FormReason::UnknownField
                    | FormReason::ValueShape,
                )
                | Why::UnsupportedStyleValue
                | Why::AmbiguousStyleDelimiter
                | Why::UnknownParameter
                | Why::DuplicateParameter
                | Why::MissingParameterValueDescription,
            ),
        ) => Some(CannotBeSent),
        (
            Code::Limit | Code::HostCapability | Code::UnsupportedSchema | Code::UnsupportedMedia,
            _,
        ) => Some(NotSupported),
        (
            Code::MissingInput
            | Code::MissingBody
            | Code::InvalidQuery
            | Code::InvalidCredential
            | Code::CredentialCollision
            | Code::MissingCredential
            | Code::CredentialOrigin
            | Code::InvalidSelection
            | Code::InvalidDestination,
            _,
        ) => Some(CannotBeSent),
        (
            Code::MissingReference
            | Code::InvalidReference
            | Code::WrongReferenceKind
            | Code::ReferenceCycle,
            _,
        ) => Some(Unusable),
        // Some client codes, such as UnsupportedValue, cover both a kind exclusion and
        // a limitation of its writer. They do not identify one refusal class.
        _ => None,
    }
}

fn check_serialized_target(target: &str, native: &request::Native<'_>) -> Result<(), Stop> {
    // The target URL is the URL Standard's serialization of the URL built, so every host
    // sends the same target. The server URL is already serialized, so a target the parser
    // would still change has a path or query it would change, which cannot be sent.
    if url::Url::parse(target).map_or(true, |url| url.as_str() != target) {
        return Err(refused_because(
            "target-unserialized",
            "The target URL built from these values would change when parsed (OA31-091).".into(),
            native.parameter_remedy("path", None),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_native() -> request::Native<'static> {
        request::identity(None, &crate::Limits::default(), crate::Kind::OpenApi32).unwrap()
    }

    #[test]
    fn preparation_checks_the_admitted_media_and_json_representation() {
        let Err(Stop::Refused(media)) = request_media("application/x*y") else {
            panic!("expected an unsupported media refusal");
        };
        assert_eq!(media.class(), Some(crate::RefusalClass::NotSupported));
        assert_eq!(
            (media.remedy().kind(), media.remedy().target()),
            ("bindingData", "/media")
        );
        assert!(media.sentence().contains("application/x*y"));

        let problem =
            exact_request_json("{", &dynamic_openapi_client::Limits::default()).unwrap_err();
        assert!(problem.message.contains("malformed JSON"));
        let action = body_remedy(Some("/request"), &crate::content::Unsendable::body(problem));
        assert_eq!((action.kind(), action.target()), ("input", "/request"));
    }

    #[tokio::test]
    async fn a_json_body_beside_a_megabyte_is_measured_exported_and_sent_alone() {
        use dynamic_openapi_client::transport::{
            BodyState, HeaderDelivery, HostCapabilities, Provenance, ResponseInput,
            TransportResult, UploadState,
        };
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Upload", "version": "1"},
            "servers": [{"url": "https://a.test"}],
            "paths": {"/upload": {"post": {
                "requestBody": {"required": true, "content": {"application/json": {}}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let source =
            JsonValue::parse(serde_json_compat::json!({"document": document}).to_string()).unwrap();
        let prepared = analysis::prepare(
            Kind::OpenApi31,
            &source,
            &crate::Options::default(),
            &CancellationToken::new(),
            &Cancellation::default(),
        )
        .unwrap();
        let (_, unit) = prepared.unit("/upload", "post").unwrap();
        let profile = unit.profile.as_ref().unwrap();
        let binding = JsonValue::parse(r#"{"path":"/upload","method":"post"}"#).unwrap();
        let data = BindingData::read(binding.view()).ok().unwrap();

        // 1 MiB beside the body in each parent, native and parsed.
        let blob = "u".repeat(1 << 20);
        let native = JsonValue::from_native(&serde_json_compat::json!({
            "blob": blob, "payload": {"a": "x", "b": [true, null]}
        }))
        .expect("a native value");
        const TOKEN: &str = r#"{"n":1.50,"e":1e2,"big":123456789012345678901234567890,"s":"é"}"#;
        let parsed = JsonValue::parse_with_limits(
            format!(r#"{{"blob":"{blob}","payload":{TOKEN}}}"#),
            crate::admitted_json_limits(),
        )
        .unwrap();
        for (parent, exact) in [(&native, r#"{"a":"x","b":[true,null]}"#), (&parsed, TOKEN)] {
            let body = request::Body::Value(parent.view().get("payload").unwrap());
            let limits = |body_bytes| dynamic_openapi_client::Limits {
                body_bytes,
                ..Default::default()
            };
            let call = |limits: &dynamic_openapi_client::Limits| {
                content(
                    &request::GivenBody {
                        body: &body,
                        at: Some("/payload"),
                        content_type: None,
                        names: Default::default(),
                        headers: Default::default(),
                    },
                    &prepared.document,
                    profile,
                    &data,
                    limits,
                    None,
                )
            };
            // One octet short of the body alone refuses, naming the setting and its bound.
            let Err(Stop::Refused(refusal)) = call(&limits(exact.len() - 1)) else {
                panic!("one octet past limits.body_bytes refuses");
            };
            assert_eq!(refusal.code(), "body-unsendable");
            assert_eq!(refusal.remedy().target(), "limits.body_bytes");
            let bound = format!("limits.body_bytes, {}", exact.len() - 1);
            assert!(refusal.sentence().to_string().contains(&bound));
            // At the bound the selected value is exported alone, exactly.
            let Ok((media, Sent::Json(value), _)) = call(&limits(exact.len())) else {
                panic!("a body at limits.body_bytes is JSON content");
            };
            assert_eq!(value.source(), exact);
            // And the existing client sends those octets.
            let builder = unit
                .operation
                .request()
                .base_url("https://a.test")
                .media(media)
                .json_exact(&value);
            let Ok(request) = dynamic_openapi_client::advanced::prepare(builder).0 else {
                panic!("the client builds the request");
            };
            let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
            let sink = seen.clone();
            let _outcome = request
                .invoke(
                    Cancellation::default(),
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        *sink.borrow_mut() = Some(wire.body().map(|b| b.to_vec()));
                        let mut response = ResponseInput::new(
                            204,
                            vec![],
                            std::sync::Arc::from([]),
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
                .await;
            let sent = seen.borrow_mut().take().flatten();
            assert_eq!(sent.as_deref(), Some(exact.as_bytes()));
        }
    }

    #[test]
    fn binary_backed_text_bodies_refuse_as_their_parsed_base64_does() {
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Upload", "version": "1"},
            "servers": [{"url": "https://a.test"}],
            "paths": {"/upload": {"post": {
                "requestBody": {"required": true, "content": {"text/plain": {}}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let source =
            JsonValue::parse(serde_json_compat::json!({"document": document}).to_string()).unwrap();
        let prepared = analysis::prepare(
            Kind::OpenApi31,
            &source,
            &crate::Options::default(),
            &CancellationToken::new(),
            &Cancellation::default(),
        )
        .unwrap();
        let (_, unit) = prepared.unit("/upload", "post").unwrap();
        let profile = unit.profile.as_ref().unwrap();
        let binding = JsonValue::parse(r#"{"path":"/upload","method":"post"}"#).unwrap();
        let data = BindingData::read(binding.view()).ok().unwrap();

        let octets = crate::response::Octets(&[0x00, 0xFF, 0xFE, 0x3E, 0x3F][..]);
        let native =
            JsonValue::from_native_with_limits(&octets, openbindings::JsonLimits::default())
                .ok()
                .unwrap();
        let parsed = JsonValue::parse(r#""AP/+Pj8=""#).unwrap();
        assert!(native.view().native_octets().is_some());
        assert_eq!(parsed.view().native_octets(), None);
        let call = |value: &JsonValue, body_bytes| {
            let limits = dynamic_openapi_client::Limits {
                body_bytes,
                ..Default::default()
            };
            content(
                &request::GivenBody {
                    body: &request::Body::Value(value.view()),
                    at: Some("/data"),
                    content_type: None,
                    names: Default::default(),
                    headers: Default::default(),
                },
                &prepared.document,
                profile,
                &data,
                &limits,
                None,
            )
        };
        let refused = |value: &JsonValue| {
            let Err(Stop::Refused(refusal)) = call(value, 7) else {
                panic!("Base64 one octet past limits.body_bytes refuses");
            };
            assert_eq!(refusal.code(), "body-unsendable");
            (
                refusal.sentence().to_string(),
                refusal.class(),
                refusal.remedy().kind().to_owned(),
                refusal.remedy().target().to_owned(),
            )
        };
        let (sentence, class, kind, target) = refused(&native);
        assert!(sentence.contains("limits.body_bytes, 7"));
        assert!(!sentence.contains("Set the binding's media"));
        assert_eq!(target, "limits.body_bytes");
        assert_eq!((sentence, class, kind, target), refused(&parsed));
        for value in [&native, &parsed] {
            let Ok((media, Sent::Written(sent), _)) = call(value, 8) else {
                panic!("Base64 at limits.body_bytes is written");
            };
            assert_eq!(media, "text/plain");
            assert_eq!(sent, b"AP/+Pj8=");
        }
    }

    #[test]
    fn preparation_fallback_keeps_the_class_and_the_action() {
        use crate::{RefusalClass, diagnostics::Code};
        for (code, class, kind, target) in [
            (
                Code::UnsupportedMedia,
                Some(RefusalClass::NotSupported),
                "implementation",
                "the selected request media",
            ),
            (
                Code::MissingReference,
                Some(RefusalClass::Unusable),
                "description",
                "",
            ),
            (
                Code::CredentialCollision,
                Some(RefusalClass::CannotBeSent),
                "context",
                "/security",
            ),
            (Code::UnsupportedValue, None, "input", ""),
        ] {
            let Stop::Refused(why) =
                unbuildable(&crate::Diagnostic::new(code), &empty_native(), "")
            else {
                panic!("preparation failed before dispatch");
            };
            assert_eq!(why.class(), class);
            assert_eq!((why.remedy().kind(), why.remedy().target()), (kind, target));
            assert!(why.sentence().contains(&format!("{code:?}")));
        }
    }

    #[test]
    fn client_preparation_reasons_outrank_shared_codes() {
        use crate::{
            RefusalClass::*,
            diagnostics::{Code, DiagnosticReason},
        };
        use dynamic_openapi_client::form::FormReason;
        for (reason, expected) in [
            (DiagnosticReason::UnsupportedStyleCombination, Excluded),
            (
                DiagnosticReason::Form(FormReason::PartMediaRequired),
                CannotBeSent,
            ),
            (
                DiagnosticReason::Form(FormReason::PartMediaMismatch),
                Unusable,
            ),
            (
                DiagnosticReason::Form(FormReason::DuplicateField),
                CannotBeSent,
            ),
            (DiagnosticReason::AmbiguousStyleDelimiter, CannotBeSent),
        ] {
            assert_eq!(
                unbuildable_class(Code::UnsupportedValue, Some(&reason)),
                Some(expected)
            );
        }
    }

    #[test]
    fn a_target_that_would_be_reserialized_has_a_fixed_reason() {
        let Err(Stop::Refused(why)) =
            check_serialized_target("https://example.test/a b", &empty_native())
        else {
            panic!("expected target refusal")
        };
        assert_eq!(why.code(), "target-unserialized");
        assert_eq!(
            (why.remedy().kind(), why.remedy().target()),
            ("input", "/path")
        );
        assert_eq!(crate::test_reason::refusal_values(&why), [r#""/path""#]);
    }

    #[test]
    fn client_preparation_reports_known_limits_and_preserves_an_undetermined_cause() {
        use crate::{Diagnostic, RefusalClass, diagnostics::Code};
        for (code, expected) in [
            (Code::Limit, Some(RefusalClass::NotSupported)),
            (Code::MissingInput, Some(RefusalClass::CannotBeSent)),
            (Code::MissingReference, Some(RefusalClass::Unusable)),
            (Code::UnsupportedValue, None),
        ] {
            let Stop::Refused(why) = unbuildable(&Diagnostic::new(code), &empty_native(), "")
            else {
                panic!("expected a preparation refusal")
            };
            assert_eq!(why.class(), expected);
            crate::test_reason::check_class(&why);
        }
    }

    #[test]
    fn an_unbuildable_request_marks_the_native_diagnostic_and_its_setting() {
        let document = dynamic_openapi_client::Document::parse(
            r#"{"openapi":"3.1.2","servers":[{"url":"https://example.test/{zone}",
                "variables":{"zone":{"default":"{invalid}"}}}],
                "paths":{"/":{"get":{"operationId":"read"}}}}"#,
            None,
            crate::Limits::default(),
        )
        .unwrap();
        let request = document.operation_id("read").unwrap().request();
        let diagnostic = dynamic_openapi_client::advanced::prepare(request)
            .0
            .unwrap_err();
        let Stop::Refused(why) = unbuildable(&diagnostic, &empty_native(), "") else {
            panic!("expected refusal")
        };
        assert_eq!(why.code(), "request-unbuildable");
        assert_eq!(why.class(), Some(crate::RefusalClass::CannotBeSent));
        assert_eq!(
            (why.remedy().kind(), why.remedy().target()),
            ("context", "/server/variables/zone")
        );
        assert_eq!(
            crate::test_reason::refusal_values(&why),
            [
                diagnostic.to_string().as_str(),
                r#""/server/variables/zone""#
            ]
        );
    }
}
