use crate::{
    Kind, OpenApi, analysis,
    binding::{BindingData, Unacted},
    challenge,
    content::Content,
    context::{Destination, Supplied},
    redirect, request, response,
    sealed::Slot,
    security, server,
    stop::{Refusal, Stop, quoted, refused_because},
};
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    exact::Value,
    inspect::Method,
    transport::{DispatchEvidence, PreparedRequest, ReplayAssurance},
};
use futures_core::Stream;
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CancellationToken, ContextChallenge, InvocationError,
    InvocationSupport, ProviderInput, ProviderIo, ProviderOutput,
};
use std::{
    borrow::Cow,
    collections::BTreeSet,
    future::{Future, Ready, ready},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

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
///
/// Implementations must report honest client outcome evidence and own
/// cancellation/cleanup. No executor or Send bound is imposed. A closure taking
/// an owned plan can implement this trait and has the same duties.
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
    /// Receive the diagnostics of the final response when the invocation completes with
    /// [`CODE_STATUS`](crate::CODE_STATUS), or with [`CODE_RESPONSE`](crate::CODE_RESPONSE)
    /// after a final response (OA31-134): its origin, status, `Retry-After` value and
    /// content. It is also called for a complete redirect response at the redirect limit.
    /// It is called once, just before the invocation ends. What the host does with them is its own; they enter no value and no
    /// outcome. The default ignores them. A host that wants them, to log why a call
    /// failed for example, implements this and binds a transport per call with
    /// [`OpenApi::share`](crate::OpenApi::share) to tell concurrent calls apart.
    fn diagnose(&self, response: &crate::ResponseDiagnostics<'_>) {
        let _ = response;
    }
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
    /// The octets the content table gives.
    Octets(Vec<u8>),
    /// `multipart/form-data` fields, which the client frames.
    Multipart(Vec<crate::form::Field>),
}

/// What the final response is read against, once the request is prepared.
struct Plan {
    /// The binding's `failure` response keys.
    failure: Vec<crate::binding::Selector>,
    response_media: Option<crate::media::Media>,
    /// The binding's output member map, which shapes a complete final 2xx.
    output: Option<response::Output>,
    /// What a final 401 to the first request asks for, when the target has a usable
    /// alternative that needs credentials at the destination.
    reauthentication: Option<Reauthentication>,
}
impl Plan {
    fn maps(&self, status: u16) -> bool {
        self.failure.iter().any(|key| key.matches(status))
    }
}
/// Enough to write a first-request 401's challenge, which is built only when one arrives.
struct Reauthentication {
    prepared: Arc<analysis::Prepared>,
    unit: usize,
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
    /// A refusal decided before any input is read: an unknown kind, retired labels
    /// included, or binding data the kinds or this implementation cannot act on.
    refusal: Option<InvocationError>,
    input: Option<ProviderInput>,
    value: Option<JsonValue>,
    output: Option<ProviderOutput>,
    execution: Option<Pin<Box<T::Execution<'a>>>>,
    /// The request the pending execution sends; the redirect step derives the next
    /// request from it and its outcome.
    sent: Option<PreparedRequest>,
    plan: Option<Plan>,
    /// Redirects followed so far.
    hops: usize,
    /// Whether any followed redirect left the destination origin (OA31-115).
    left_origin: bool,
    emitting: Option<Emit>,
    control: openbindings_invocation::Cancellation,
    cancellation: Cancellation,
    work: CancellationToken,
    /// Whether the request sent is a HEAD request, whose response carries no content.
    head: bool,
    /// Whether the request sent has a safe method (RFC 9110 section 9.2.1).
    safe: bool,
    /// Why the final response could not become a value, or its status is not mapped, which
    /// the host's diagnostics carry.
    reason: Option<String>,
    done: bool,
}
impl<T: Transport> InvocationFuture<'_, T> {
    /// Enter the transport with `request`, a separate call per hop, keeping the request
    /// for the redirect step, which needs the request that produced each outcome.
    fn send(&mut self, request: PreparedRequest) {
        self.head = matches!(request.method(), Method::Head);
        self.safe = matches!(
            request.method(),
            Method::Get | Method::Head | Method::Options | Method::Trace
        );
        self.sent = Some(request.clone());
        self.execution = Some(Box::pin(
            self.provider
                .transport
                .execute(request, self.cancellation.clone()),
        ));
    }
    /// The outcome of a complete final response of `status`.
    fn conclude(
        &mut self,
        outcome: &Outcome,
        status: u16,
    ) -> Result<Option<JsonValue>, InvocationError> {
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        let options = &self.provider.options;
        let reason = &mut self.reason;
        let mut read = |read: Result<Option<JsonValue>, response::Unread>| {
            read.map_err(|unread| {
                let (error, why) = unread.split();
                *reason = why;
                error
            })
        };
        let content = || {
            response::content(
                outcome,
                status,
                self.head,
                plan.response_media.as_ref(),
                &options.limits,
            )
        };
        if (200..300).contains(&status) {
            let value = read(content())?;
            return match &plan.output {
                Some(output) => {
                    let headers = outcome
                        .headers()
                        .ok_or_else(InvocationError::execution_failed)?;
                    read(output.shape(headers, value).map(Some))
                }
                None => Ok(value),
            };
        }
        // A 401 that answers the invocation's only transmission asks for credentials for the
        // destination when the target can use some there; it never reaches `failure`. Only
        // transmission means no redirect followed, and either a safe method, which requested
        // no effect whatever a host resent, or a host that declared it resends nothing: a
        // host that manages its own resending may have sent the request twice.
        if status == 401
            && self.hops == 0
            && (self.safe || outcome.replay_assurance() == Some(ReplayAssurance::NoReplayDeclared))
            && let Some(again) = &plan.reauthentication
        {
            let unit = &again.prepared.units[again.unit];
            let profile = unit
                .profile
                .as_ref()
                .map_err(|_| InvocationError::execution_failed())?;
            let challenge = security::rejected(
                profile,
                &again.destination,
                again.server.as_deref(),
                options,
                &self.work,
            );
            // A request was sent, so a challenge that cannot be written within the budget
            // is no refusal: it ends the exchange unsuccessfully.
            return Err(if challenge.code() == "ERR_REFUSED" {
                InvocationError::execution_failed()
            } else {
                challenge
            });
        }
        // A 407 comes from a proxy, not the API, and is never mapped.
        if status != 407 && plan.maps(status) {
            return read(content());
        }
        *reason = Some(if status == 407 {
            "the final status is 407, which comes from a proxy, not the API, and is never mapped (OA31-117)".to_owned()
        } else {
            format!(
                "the final status {status} is not a 2xx, and the binding's failure lists no key for it (OA31-117)"
            )
        });
        Err(unmapped())
    }
}
impl<T: Transport> Unpin for InvocationFuture<'_, T> {}
impl<T: Transport> Drop for InvocationFuture<'_, T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}
impl<T: Transport> Future for InvocationFuture<'_, T> {
    type Output = Result<(), InvocationError>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(!this.done, "polled completed adapter job");
        let result = loop {
            if Pin::new(&mut this.control).poll(cx).is_ready() {
                this.cancellation.cancel();
                break Poll::Ready(Err(InvocationError::cancelled()));
            }
            // An unknown kind or unusable binding data refuses before any input is read.
            if let Some(refusal) = this.refusal.take() {
                this.input = None;
                break Poll::Ready(Err(refusal));
            }
            if let Some(input) = &mut this.input {
                let value = match Pin::new(input).poll_next(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(value) => value,
                };
                if let Some(value) = value {
                    if this.value.is_some() {
                        this.input = None;
                        break Poll::Ready(Err(InvocationError::refused()));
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
                    Err(stop) => break Poll::Ready(Err(stop.into())),
                };
                if this.work.is_cancelled() {
                    break Poll::Ready(Err(InvocationError::cancelled()));
                }
                this.plan = Some(plan);
                this.send(prepared);
            }
            if let Some(execution) = &mut this.execution {
                let outcome = match execution.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(outcome) => outcome,
                };
                this.execution = None;
                let sent = this
                    .sent
                    .take()
                    .expect("the request that produced the outcome");
                if outcome.cancelled() {
                    break Poll::Ready(Err(InvocationError::cancelled()));
                }
                // A request the host or the client's admission shows was never dispatched was
                // not sent: before the first request is sent the invocation is refused; after
                // a redirect, the exchange fails.
                if outcome.dispatch() == DispatchEvidence::NotDispatched {
                    break Poll::Ready(Err(if this.hops == 0 {
                        InvocationError::refused()
                    } else {
                        InvocationError::execution_failed()
                    }));
                }
                let redirect_reason = match redirect::step(&sent, &outcome, &mut this.left_origin) {
                    Ok(next) => {
                        // Cancellation is checked between hops, before the transport is
                        // entered again.
                        if this.work.is_cancelled() {
                            break Poll::Ready(Err(InvocationError::cancelled()));
                        }
                        this.hops += 1;
                        this.send(next);
                        continue;
                    }
                    Err(redirect::End::Final) => None,
                    Err(redirect::End::CredentialOrigin(origin)) => Some(format!(
                        "a redirect to {origin} would carry the query credential"
                    )),
                    Err(redirect::End::Limit(maximum)) => {
                        if let Some(diagnostics) =
                            response::ResponseDiagnostics::of(&sent, &outcome, this.head)
                        {
                            this.provider.transport.diagnose(
                                &diagnostics
                                    .with_reason(Some(format!("more than {maximum} redirects"))),
                            );
                        }
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                    Err(redirect::End::Failed) => {
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                };
                let concluded =
                    response::complete(&outcome).and_then(|status| this.conclude(&outcome, status));
                match concluded {
                    Ok(Some(value)) => {
                        this.emitting =
                            Some(emit(this.output.take().expect("one output owner"), value));
                    }
                    Ok(None) => break Poll::Ready(Ok(())),
                    Err(e) => {
                        // Both codes follow a complete final response, whose diagnostics
                        // the host may have (OA31-134); the error carries none of them.
                        if matches!(e.code(), crate::CODE_STATUS | crate::CODE_RESPONSE)
                            && let Some(diagnostics) =
                                response::ResponseDiagnostics::of(&sent, &outcome, this.head)
                        {
                            this.provider.transport.diagnose(
                                &diagnostics.with_reason(redirect_reason.or(this.reason.take())),
                            );
                        }
                        break Poll::Ready(Err(e));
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
            refusal: admit(&request).err().map(InvocationError::from),
            request,
            input: Some(input),
            value: None,
            output: Some(output),
            execution: None,
            sent: None,
            plan: None,
            hops: 0,
            left_origin: false,
            emitting: None,
            control: work.cancelled(),
            cancellation: Cancellation::default(),
            work,
            head: false,
            safe: false,
            reason: None,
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
            Ok(PreRequest::Ready) => Ok(None),
            Ok(PreRequest::Challenge(challenge)) => Ok(Some(challenge)),
            Ok(PreRequest::Refused(_)) => Err(InvocationError::refused()),
            Err(error) => Err(error),
        })
    }
}
impl<T: Slot> InvocationSupport for OpenApi<T> {
    /// True exactly for the two kinds, and only once a transport is bound.
    fn can_invoke(&self, kind: &str) -> bool {
        T::INVOKES && Kind::from_label(kind).is_some()
    }
}
/// What a call of a binding would do before its first request, decided by
/// [`OpenApi::pre_request`] without sending anything.
#[derive(Debug)]
#[non_exhaustive]
pub enum PreRequest {
    /// Every step before the first request passes: a call would send its request to the
    /// host's transport.
    Ready,
    /// A call would be refused before any request. Its portable record is `ERR_REFUSED`
    /// with no data; this is this implementation's reason, which that record never carries:
    /// a static code, such as `parameter-required-absent` or `credentials-origin-invalid`,
    /// and for some codes a message naming what failed ([`Refusal`]). A source the adapter
    /// cannot prepare gives its source check code, such as `source-limit`.
    Refused(Refusal),
    /// A call would complete with this context challenge (`CONTEXT_REQUIRED`).
    Challenge(ContextChallenge),
}

impl<T> OpenApi<T> {
    /// What a call of `request`'s binding would do before its first request, with `input`
    /// as the call's one input value (`None` for input that closes without one): every step
    /// the call takes before entering the transport, in the call's order, sending nothing
    /// and entering no transport. A host that receives `ERR_REFUSED` from a call can ask
    /// this for the reason to show, outside the portable record.
    ///
    /// A call that would end otherwise before any request, such as one naming an absent
    /// binding, gives that portable error. A call also ends before any request when its
    /// input sends a second value or its transport refuses the request, as a host's
    /// destination policy may; those only the call itself shows.
    pub fn pre_request(
        &self,
        request: &BindingRequest,
        input: Option<&JsonValue>,
    ) -> Result<PreRequest, InvocationError> {
        let control = CancellationToken::new();
        let decided = admit(request).and_then(|()| {
            prepare_request(self, request, input, &control, &Cancellation::default())
        });
        pre_request_result(decided)
    }

    /// Evaluate the same input-independent checks as the portable preflight.
    /// A refusal retains its reason. Ready means the binding and context pass
    /// those checks. An invocation still checks its input before dispatch.
    pub fn preflight_details(
        &self,
        request: &BindingRequest,
        control: &CancellationToken,
    ) -> Result<PreRequest, InvocationError> {
        pre_request_result(preflight(self, request, control))
    }
}

fn pre_request_result<T>(result: Result<T, Stop>) -> Result<PreRequest, InvocationError> {
    match result {
        Ok(_) => Ok(PreRequest::Ready),
        Err(Stop::Refused(reason)) => Ok(PreRequest::Refused(reason)),
        Err(Stop::Ended(error)) => match error.context_required() {
            Some(challenge) => Ok(PreRequest::Challenge(challenge)),
            None => Err(error),
        },
    }
}

const SERVER: &str = "Choose the operation server to send the request to.";
const BASE: &str = "The operation's server URL is relative and has no base an HTTP request can be sent from; supply a base URL of your own.";
const LIVE_BASE: &str = "The operation's server comes from a referenced resource on another origin, which also gives its origin; supply a base URL of your own to send the request there.";
const LIVE: &str = "The operation's server comes from a referenced resource on another origin; name it to send the request there.";
const BASE_REFUSED: &str = "The operation's server URL is relative and has no base an HTTP request can be sent from, or resolves to a URL that is not http or https, and this host accepts no base URL of the caller's own, so the request cannot be sent (OA31-130).";
const LIVE_BASE_REFUSED: &str = "The operation's server comes from a referenced resource on another origin, which only a base URL of the caller's own can name, and this host accepts none, so the request cannot be sent (OA31-130).";

/// What can be refused before any input is read or the source is prepared: an unknown
/// kind, retired labels included, and binding data that is not valid under the kind or
/// carries an expression, which needs an evaluator this implementation does not have.
fn admit(request: &BindingRequest) -> Result<(), Stop> {
    let binding = request
        .interface
        .binding(&request.binding)
        .ok_or_else(InvocationError::binding_not_found)?;
    let kind = Kind::from_label(binding.source().kind()).ok_or_else(|| {
        refused_because(
            "unsupported-kind",
            format!(
                "The binding's source has the kind {}, which this provider does not implement; it implements {} and {}.",
                quoted(binding.source().kind()),
                crate::KIND_31,
                crate::KIND_30
            ),
        )
    })?;
    let data = binding.data().ok_or_else(data_absent)?;
    BindingData::read(data.view(), kind)
        .map(|_| ())
        .map_err(|unacted| unacted_refusal(data.view(), unacted))
}

/// The refusal of a binding with no data, which the kinds require.
fn data_absent() -> Stop {
    refused_because(
        "binding-data-invalid",
        "The binding has no data; the kind requires an object naming the target by path and method (OA31-024).".to_owned(),
    )
}

/// The refusal of binding data a call cannot act on: data not valid under the kind, whose
/// message says which member is at fault, or data carrying a JSONata expression, whose
/// message names the members that carry one.
fn unacted_refusal(data: openbindings::JsonRef<'_>, unacted: Unacted) -> Stop {
    if let Unacted::Invalid(why) = unacted {
        return refused_because(
            unacted.reason(),
            format!("The binding data is not valid under the kind: {why} (OA31-024)."),
        );
    }
    let members: Vec<&str> = ["input", "output", "failure"]
        .into_iter()
        .filter(|member| {
            data.get(member)
                .is_some_and(|v| v.kind() == openbindings::JsonKind::String)
        })
        .collect();
    let (members, verb) = match members.as_slice() {
        [one] => ((*one).to_owned(), "is a JSONata expression"),
        [first, second] => (format!("{first} and {second}"), "are JSONata expressions"),
        _ => (
            "input, output and failure".to_owned(),
            "are JSONata expressions",
        ),
    };
    refused_because(
        unacted.reason(),
        format!(
            "The binding's {members} {verb}, which this implementation does not evaluate, so it cannot act on the binding."
        ),
    )
}

/// Elect an effective server from the caller's `server`, or the challenge or refusal the
/// kinds give instead: the base URL the client builds the target from, as the URL Standard
/// serializes it, its destination, and the server fields applied, as JSON text.
fn elect(
    p: &analysis::Prepared,
    profile: &analysis::Profile,
    supplied: &Supplied<'_>,
    options: &crate::Options,
) -> Result<(String, Destination, Option<String>), Stop> {
    // A host that refuses a caller's base URL has no challenge offer one, and refuses a
    // server only one could stand for.
    let base_url = options.caller_base_url;
    let needs_base_url = |message: &str, refused: &str| {
        if base_url {
            challenge::base_url(message, options.result_bytes)
        } else {
            refused_because("server-needs-base-url", refused.to_owned())
        }
    };
    let (server, choice) = match server::choose(&profile.servers, supplied.server)? {
        server::Chosen::Server(server, choice) => (server, choice),
        server::Chosen::Ask(offered, kept) => {
            let declared: Vec<_> = offered.iter().map(|s| s.declared()).collect();
            return Err(challenge::server(
                SERVER,
                &declared,
                &kept,
                &[],
                base_url,
                options.result_bytes,
            ));
        }
        server::Chosen::BaseUrl => return Err(needs_base_url(BASE, BASE_REFUSED)),
    };
    // One URL declared with different variables elects a server only when the supplied
    // variables make every declaration expand alike; otherwise the missing ones are asked
    // for, beside the ones already chosen.
    let undecided = server.undecided(&choice, options.limits.target_bytes)?;
    if !undecided.is_empty() {
        return Err(challenge::server(
            SERVER,
            &[server.declared()],
            &choice.kept(server),
            &undecided,
            base_url,
            options.result_bytes,
        ));
    }
    // The destination keys the credentials: the origin of the server URL after election,
    // variable substitution and relative resolution. The client builds the target from the
    // URL Standard's serialization of that server URL.
    let (base, destination) = server.target(&choice, options.limits.target_bytes)?;
    // A server from a retrieved entry or a referenced resource goes only to the origin
    // of `location` as written unless context names the destination (OA31-094/095).
    let location = p
        .data
        .get("location")
        .and_then(|l| l.as_str())
        .and_then(|l| url::Url::parse(l).ok())
        .map(|l| l.origin().ascii_serialization());
    if !server.admits_live(
        &choice,
        &destination,
        location.as_deref(),
        p.data.get("document").is_none(),
    ) {
        // An origin a relative server takes from its document's base is named only by a
        // base URL of the caller's own.
        let Some(names) = server.authority_variables() else {
            return Err(needs_base_url(LIVE_BASE, LIVE_BASE_REFUSED));
        };
        // The origin's variables not yet supplied are asked for, and every variable already
        // chosen is required again unchanged.
        let missing: Vec<&str> = names
            .into_iter()
            .filter(|name| choice.supplied(name).is_none())
            .collect();
        return Err(challenge::server(
            LIVE,
            &[server.declared()],
            &choice.kept(server),
            &missing,
            base_url,
            options.result_bytes,
        ));
    }
    Ok((base, destination, choice.applied(server)))
}

/// The refusal of a target this implementation has no profile for, by its reason, saying
/// what a pull's report says of it: the rule or this implementation's limit, and what the
/// target's declarations show of it, naming only what the document declares.
fn unprofiled(
    p: &analysis::Prepared,
    unit: &analysis::Unit,
    code: &'static str,
    control: &CancellationToken,
) -> Stop {
    match crate::pull::explained(p, unit, code, control) {
        Ok(message) => refused_because(code, message),
        Err(_) if control.is_cancelled() => InvocationError::cancelled().into(),
        Err(_) => refused_because(code, crate::pull::profile_message(code).to_owned()),
    }
}

/// The data of the binding a request names; binding data must be present.
fn binding_data(request: &BindingRequest) -> Result<JsonValue, Stop> {
    request
        .interface
        .binding(&request.binding)
        .ok_or_else(InvocationError::binding_not_found)?
        .data()
        .ok_or_else(data_absent)
}

/// A binding's data and the prepared source and target it names, once what a call checks of
/// them before reading its input has passed: binding data the kinds and this implementation
/// act on, a source the adapter can prepare, a target the source enumerates whose profile
/// this implementation supports, and a member map and `media` the target can use.
fn bound<'d, T>(
    provider: &OpenApi<T>,
    request: &BindingRequest,
    data: &'d JsonValue,
    control: &CancellationToken,
) -> Result<(BindingData<'d>, Arc<analysis::Prepared>, usize), Stop> {
    let binding = request
        .interface
        .binding(&request.binding)
        .ok_or_else(InvocationError::binding_not_found)?;
    let source = binding.source();
    // A source that cannot be prepared refuses with the source's own code, as a check
    // reports it.
    let p = provider
        .prepare(source.kind(), source.data().as_ref(), control)
        .map_err(|error| {
            if control.is_cancelled() {
                Stop::from(InvocationError::cancelled())
            } else {
                refused_because(error.code(), crate::description::source_message(&error))
            }
        })?;
    let data = BindingData::read(data.view(), p.kind)
        .map_err(|unacted| unacted_refusal(data.view(), unacted))?;
    let (unit_index, unit) = p.unit(data.path, data.method).ok_or_else(|| {
        refused_because(
            "target-absent",
            format!(
                "The source has no operation at the binding's path {} and method {}.",
                quoted(data.path),
                data.method
            ),
        )
    })?;
    let profile = unit
        .profile
        .as_ref()
        .map_err(|code| unprofiled(&p, unit, code, control))?;
    // Check the static slots and any media match already required by the declaration.
    if let Some((reason, said)) = data.unusable_because(profile) {
        return Err(refused_because(reason, said));
    }
    Ok((data, p, unit_index))
}

/// The base URL a call builds its target from, its destination and the server fields the
/// attempt applied, as JSON text, from the checked context: a base URL of the caller's own
/// where the host accepts one, which names the destination itself, else the effective
/// server [`elect`] chooses.
fn destination(
    p: &analysis::Prepared,
    profile: &analysis::Profile,
    supplied: &Supplied<'_>,
    options: &crate::Options,
) -> Result<(String, Destination, Option<String>), Stop> {
    match &supplied.base_url {
        Some(_) if !options.caller_base_url => Err(refused_because(
            "caller-base-url-refused",
            "Context gives server.baseUrl, and this host accepts no base URL of the caller's own; name a declared server with server.url instead.".to_owned(),
        )),
        Some((base, written)) => {
            let destination = Destination::of(base).ok_or_else(|| {
                refused_because(
                    "base-url-invalid",
                    crate::context::BASE_URL_INVALID.to_owned(),
                )
            })?;
            let applied = format!("{{\"baseUrl\":{written}}}");
            Ok((base.clone(), destination, Some(applied)))
        }
        None => elect(p, profile, supplied, options),
    }
}

/// What a preflight predicts from the binding and the context alone, without input: the
/// server or credential challenge a call would complete with, `None` when it needs neither,
/// or the refusal every call of the binding with this context meets, whatever its input.
fn preflight<T>(
    provider: &OpenApi<T>,
    request: &BindingRequest,
    control: &CancellationToken,
) -> Result<(), Stop> {
    let options = &provider.options;
    admit(request)?;
    let data = binding_data(request)?;
    let (data, p, unit_index) = bound(provider, request, &data, control)?;
    let unit = &p.units[unit_index];
    let profile = unit
        .profile
        .as_ref()
        .map_err(|code| unprofiled(&p, unit, code, control))?;
    // A member map's constants are in every call, so one a call refuses at step 3
    // refuses them all.
    let (emitted, mut totals) = constant_defects(&data, &p, profile, options, control)?;
    let supplied = Supplied::read(
        request.context.as_ref().map(|c| c.value().value()),
        options.context_bytes,
    )?;
    security::named_collides(profile, &supplied, &emitted)?;
    let (base, destination, applied) = destination(&p, profile, &supplied, options)?;
    // Every call counts the base URL with its values, as the constants are counted.
    totals.text(base.len());
    if !totals.within(&options.limits) {
        return Err(request::input_limit(&options.limits));
    }
    security::select(
        security::Selection {
            profile,
            supplied: &supplied,
            destination: &destination,
            server: applied.as_deref(),
            emitted: &emitted,
            totals,
        },
        options,
        control,
    )?;
    Ok(())
}

fn prepare_request<T>(
    provider: &OpenApi<T>,
    request: &BindingRequest,
    value: Option<&JsonValue>,
    control: &CancellationToken,
    cancellation: &Cancellation,
) -> Result<(PreparedRequest, Plan), Stop> {
    let options = &provider.options;
    let data = binding_data(request)?;
    let (data, p, unit_index) = bound(provider, request, &data, control)?;
    let unit = &p.units[unit_index];
    let profile = unit
        .profile
        .as_ref()
        .map_err(|code| unprofiled(&p, unit, code, control))?;
    // The native request, and every check that needs no context, come before any
    // challenge: a request that can be refused is refused, never challenged first.
    let native = match data.input {
        Some(map) => request::mapped(map, value)?,
        None => request::identity(value)?,
    };
    let input = unit.operation.request().cancellation(cancellation.clone());
    let (mut input, mut totals) =
        request::parameters(&native, profile, &options.limits, control, input)?;
    // A request matches a concrete Paths key before a templated one, so a templated target
    // whose path expands to a concrete key cannot be sent: the server would read it as the
    // other operation. The path is expanded here, within the target budget, before any
    // context is read; the target the client builds is checked again below.
    let templated = data.path.contains('{');
    if templated
        && let Some(key) = request::expanded_path(data.path, &native, profile, &options.limits)?
            .and_then(|path| p.concrete.get(&path))
    {
        return Err(collision(data.path, "the input's values", key));
    }
    // The body becomes content under the media type chosen, by the content table's first
    // row that matches.
    let body = native
        .body
        .as_ref()
        .map(|body| {
            content(
                body,
                native.body_at.as_deref(),
                profile,
                data.media,
                &options.limits,
            )
        })
        .transpose()?;
    // The client's totals over the call's values, so far as they are known before context:
    // the parameters, the body and the `Accept` line.
    if let Some((_, _, taken)) = &body {
        totals.add(*taken);
    }
    let accept = profile.responses.accept(&data);
    if let Some(accept) = &accept {
        totals.text("Accept".len().saturating_add(accept.len()));
    }
    if !totals.within(&options.limits) {
        return Err(request::input_limit(&options.limits));
    }
    // The context is admitted whole and checked before any member is used.
    let supplied = Supplied::read(
        request.context.as_ref().map(|c| c.value().value()),
        options.context_bytes,
    )?;
    // A chosen alternative whose credential would share a name only the input emits refuses
    // before its server or credential is asked for: election never depends on the input.
    let emitted = request::emitted(&native, profile);
    security::named_collides(profile, &supplied, &emitted)?;
    let (base, destination, applied) = destination(&p, profile, &supplied, options)?;
    // The base URL counts too, and is known before any credential is asked for, as are the
    // scheme names and origin each credential adds and the values context already holds,
    // which the security selection counts. Past that only a credential value context does
    // not hold yet adds to the totals, and a refusal for it comes after the answer that
    // supplies it.
    totals.text(base.len());
    if !totals.within(&options.limits) {
        return Err(request::input_limit(&options.limits));
    }
    input = input.base_url(&base);
    match body {
        Some((media, Sent::Json(body), _)) => input = input.media(media).json_exact(&body),
        Some((media, Sent::Octets(octets), _)) => input = input.media(media).raw_body(octets),
        Some((media, Sent::Multipart(fields), _)) => {
            // Each media-branch field's parts, which the builder copies as it admits the
            // fields, and each style-branch field's exact value, which the client serializes
            // into parts without `Content-Type`.
            let parts = crate::form::client_parts(&fields);
            input = input
                .media(media)
                .form_fields(crate::form::client_fields(&fields, &parts));
        }
        None => {}
    }
    if let Some(accept) = &accept {
        input = input.header(Header::new("Accept", accept.as_ref()));
    }
    input = security::apply(
        security::Selection {
            profile,
            supplied: &supplied,
            destination: &destination,
            server: applied.as_deref(),
            emitted: &emitted,
            totals,
        },
        options,
        control,
        input,
    )?;
    // The client refuses a request it cannot build within its limits or from what it was
    // given.
    let prepared = dynamic_openapi_client::advanced::prepare(input)
        .0
        .map_err(|diagnostic| unbuildable(&diagnostic))?;
    // The checks made before context was read, on what the client built.
    if templated && let Some(key) = concrete_target(prepared.target(), &base, &p.concrete) {
        return Err(collision(data.path, "the values given", key));
    }
    // A header parameter is one field line whose value is visible US-ASCII, space and tab,
    // not beginning or ending with space or tab.
    if let Some(header) = prepared
        .headers()
        .iter()
        .find(|h| profile.declares("header", h.name()) && !request::ascii_field_value(h.value()))
    {
        return Err(request::value_unsendable(
            "header",
            &header.name().to_ascii_lowercase(),
            "a header carries only a field value: visible US-ASCII characters, space and tab, not beginning or ending with space or tab (OA31-071)",
        ));
    }
    // The target URL is the URL Standard's serialization of the URL built, so every host
    // sends the same target. The server URL is already serialized, so a target the parser
    // would still change has a path or query it would change, which cannot be sent.
    if url::Url::parse(prepared.target()).map_or(true, |url| url.as_str() != prepared.target()) {
        return Err(refused_because(
            "target-unserialized",
            "The target URL the client built for these values is one the URL parser would still change, so hosts would not all send it alike and it cannot be sent (OA31-091).".to_owned(),
        ));
    }
    let reauthentication =
        security::reauthenticates(profile, &destination, options).then(|| Reauthentication {
            prepared: p.clone(),
            unit: unit_index,
            destination,
            server: applied,
        });
    Ok((
        prepared,
        Plan {
            failure: data.failure,
            response_media: data.response_media,
            output: data.output.as_ref().map(response::Output::of),
            reauthentication,
        },
    ))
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
    body: &request::Body<'_>,
    at: Option<&str>,
    profile: &'p analysis::Profile,
    media: Option<&'p str>,
    limits: &dynamic_openapi_client::Limits,
) -> Result<(Cow<'p, str>, Sent, request::Totals), Stop> {
    if profile.trace {
        return Err(refused_because(
            analysis::TRACE_UNSENDABLE,
            "A TRACE request carries no content (OA31-109), and the request gives a body; leave it out.".to_owned(),
        ));
    }
    let what = match at {
        Some(_) => "The request gives a body",
        None => "The binding's member map gives a constant body",
    };
    let declared = profile
        .body
        .as_ref()
        .ok_or_else(|| request::body_undeclared(what))?;
    let (sent, form) = declared
        .elect(media)
        .ok_or_else(|| refused_because("request-media-unchosen", declared.unchosen(media)))?;
    // A media type the client's parser cannot read, such as `application/x*y`, which RFC
    // 9110 admits, is this implementation's limit.
    let parsed = crate::media::Media::parse(sent)
        .filter(crate::media::Media::client_reads)
        .ok_or_else(|| {
            refused_because(
                "request-media-unimplemented",
                format!(
                    "The request media {} is one the client cannot read as a media type, such as one holding * in a token, so this implementation does not send it; name another declared key in the binding's media.",
                    quoted(sent)
                ),
            )
        })?;
    // A form body whose member has a property schema of another dialect than OAS's own or
    // JSON Schema 2020-12 is unusable (OA31-079).
    if form.dialect
        && (parsed.row() == crate::media::Row::Form || parsed.is("multipart", "form-data"))
    {
        return Err(refused_because(
            crate::pull::BODY_DIALECT,
            format!(
                "A member of the form under {} has a property schema of a dialect other than OAS's own or JSON Schema 2020-12, which makes the request body unusable (OA31-079).",
                quoted(sent)
            ),
        ));
    }
    // A string or member name holding an unpaired surrogate cannot be sent under any media
    // type (OA31-053), whatever the media's own serializer would do with it.
    if !request::decodes(body.view()) {
        return Err(refused_because(
            "body-unsendable",
            unsendable_message(
                sent,
                at,
                &crate::content::Unsendable::body(request::SURROGATE),
            ),
        ));
    }
    let unsendable = |why: crate::content::Unsendable| {
        let message = unsendable_message(sent, at, &why);
        match why.class {
            Some(class) => crate::stop::classified("body-unsendable", message, class),
            None => refused_because("body-unsendable", message),
        }
    };
    let content = crate::content::content(sent, body.view(), form, limits).map_err(unsendable)?;
    let sent = match &content {
        Content::Labelled(_) => Cow::Owned(format!("{sent}; charset=utf-8")),
        Content::FramedMultipart(_, boundary) => Cow::Owned(format!("{sent}; boundary={boundary}")),
        _ => Cow::Borrowed(sent),
    };
    let mut totals = request::Totals::default();
    totals.text(sent.len());
    let content = match content {
        Content::Json => {
            let value = Value::parse(body.text(), limits.clone()).map_err(|diagnostic| {
                unsendable(crate::content::Unsendable::body(
                    if diagnostic.code() == dynamic_openapi_client::diagnostics::Code::Limit {
                        format!(
                            "the client takes JSON only within limits.depth, {}, and limits.nodes, {}",
                            limits.depth, limits.nodes
                        )
                    } else {
                        format!("the client cannot read it as JSON: {diagnostic}")
                    },
                ))
            })?;
            totals.value(&value);
            Sent::Json(value)
        }
        Content::Octets(octets)
        | Content::Labelled(octets)
        | Content::FramedMultipart(octets, _) => Sent::Octets(octets),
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

/// What a `body-unsendable` refusal says: where the body, or the body member that caused it,
/// is in the input value, or that it is the binding's literal, then the media type it cannot
/// be sent as and why. A pointer names where a value is, never the value.
fn unsendable_message(sent: &str, at: Option<&str>, why: &crate::content::Unsendable) -> String {
    let member = why
        .member
        .as_deref()
        .map(|name| format!("/{}", request::pointer_token(name)));
    let what = match (at, &member) {
        (Some(at), Some(member)) => format!("The body member at {at}{member}"),
        (Some(""), None) => "The body, the input members no other slot names,".to_owned(),
        (Some(at), None) => format!("The body at {at}"),
        (None, Some(member)) => {
            format!("The body member at {member} of the binding's literal body")
        }
        (None, None) => "The binding's literal body".to_owned(),
    };
    format!("{what} cannot be sent as {sent}: {}.", why.reason)
}

/// What every call of a binding meets at step 3, whatever its input: its member map's
/// constants checked and serialized as a call checks them, a templated path they alone
/// expand to a concrete Paths key, a constant body's content, and the client's totals over
/// the constants and the `Accept` line, which every call holds. The query names the
/// constants emit, which a credential cannot share, are returned with those totals.
fn constant_defects<'d>(
    data: &BindingData<'d>,
    p: &analysis::Prepared,
    profile: &analysis::Profile,
    options: &crate::Options,
    control: &CancellationToken,
) -> Result<(BTreeSet<&'d str>, request::Totals), Stop> {
    let (emitted, mut totals) = match data.input {
        Some(map) => {
            let constants = request::mapped(map, None)?;
            let mut totals = request::constants(&constants, profile, &options.limits, control)?;
            if data.path.contains('{')
                && let Some(key) =
                    request::expanded_path(data.path, &constants, profile, &options.limits)?
                        .and_then(|path| p.concrete.get(&path))
            {
                return Err(collision(data.path, "its member map's constants", key));
            }
            if let Some(body) = &constants.body {
                totals.add(content(body, None, profile, data.media, &options.limits)?.2);
            }
            (request::emitted(&constants, profile), totals)
        }
        None => (BTreeSet::new(), request::Totals::default()),
    };
    let accept = profile.responses.accept(data);
    if let Some(accept) = &accept {
        totals.text("Accept".len().saturating_add(accept.len()));
    }
    if !totals.within(&options.limits) {
        return Err(request::input_limit(&options.limits));
    }
    Ok((emitted, totals))
}

/// The refusal of a request the client cannot build from what it was given, saying what
/// the client reports and the setting that would admit it, when one would. It names no value.
fn unbuildable(diagnostic: &dynamic_openapi_client::Diagnostic) -> Stop {
    let setting = diagnostic
        .setting()
        .map(|setting| format!(" The client names the setting {setting}."))
        .unwrap_or_default();
    refused_because(
        "request-unbuildable",
        format!(
            "The client cannot build the request from the values given: it reports \"{diagnostic}\".{setting}"
        ),
    )
}

/// The Paths key without templates whose path, with the same base URL, is a target's path:
/// the base URL's path, less one trailing `/`, followed by one of `concrete`.
fn concrete_target<'c>(
    target: &str,
    base: &str,
    concrete: &'c BTreeSet<String>,
) -> Option<&'c String> {
    let (Ok(target), Ok(base)) = (url::Url::parse(target), url::Url::parse(base)) else {
        return None;
    };
    let base = base.path();
    let base = base.strip_suffix('/').unwrap_or(base);
    let rest = target.path().strip_prefix(base)?;
    concrete.get(&analysis::uppercase_escapes(rest))
}

/// The refusal of a templated `path` that expands, with `values`, to the path of `key`, a
/// Paths key without templates, which OAS matches first (OA31-092). It names the two keys,
/// both the document's, never a value.
fn collision(path: &str, values: &str, key: &str) -> Stop {
    refused_because(
        "path-concrete-collision",
        format!(
            "The binding's path {} expands, with {values}, to the path of the Paths key {}, which has no templates and which OAS matches first, so it cannot be sent (OA31-092).",
            quoted(path),
            quoted(key)
        ),
    )
}
