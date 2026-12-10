use crate::{
    Kind, OpenApi, OpenApiDiagnostic, analysis,
    binding::{BindingData, Unacted},
    challenge,
    content::Content,
    context::{Destination, Supplied},
    redirect, request, response,
    sealed::Slot,
    security, server,
    stop::{Refusal, Stop, quoted, refused_because},
};
use crate::{Message, Remedy};
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    exact::Value,
    inspect::Method,
    transport::{DispatchEvidence, PreparedRequest, ReplayAssurance},
};
use futures_core::Stream;
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingRequest, CanActOnKind, CancellationToken, ContextChallenge,
    InvocationError, ProviderInput, ProviderIo, ProviderOutput,
};
use std::{
    borrow::Cow,
    future::{Future, Ready, ready},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
}

impl TransportReport {
    /// Report that a supported content decoder rejected the complete encoded bytes.
    /// The outcome must preserve the received status, coding headers and wire body
    /// with complete delivery. An unsupported coding, incomplete transfer, cancellation
    /// or configured limit does not establish this reason.
    pub fn invalid_content_coding(&self) {
        self.invalid_content_coding.store(true, Ordering::Relaxed);
    }

    fn has_invalid_content_coding(&self) -> bool {
        self.invalid_content_coding.load(Ordering::Relaxed)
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
    Fields(Vec<(String, Value)>),
}

/// What the final response is read against, once the request is prepared.
struct Plan {
    prepared: Arc<analysis::Prepared>,
    unit: usize,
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
    /// A refusal decided before any input is read: an unknown kind, retired labels
    /// included, or binding data the kinds or this implementation cannot act on.
    refusal: Option<Stop>,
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

    /// The next step after a service answers with a different type or subtype.
    fn media_mismatch(
        &self,
        plan: &Plan,
        status: u16,
        received: &[u8],
    ) -> (response::ResponseReason, Message, Remedy) {
        let options = &self.provider.options;
        let unit = &plan.prepared.units[plan.unit];
        let profile = unit.profile.as_ref().expect("prepared request's profile");
        let Some(selector) =
            response::declared_representation(received, &profile.responses, status)
        else {
            return (response::ResponseReason::ResponseMediaUndeclared, concat!(
                "The service sent a media type its description does not declare for this status (OA31-105). ",
                "Declare the type for this status in the description to select it with responseMedia. ",
                "If you remove responseMedia to accept the reply, check the operation's output schema ",
                "and the Accept header sent to the service"
            ).into(), Remedy::description(format!("{}/responses", unit.source_ref)).stated());
        };
        let mut projector = crate::projection::Projector::new(
            &plan.prepared,
            &self.work,
            &self.cancellation,
            options.result_bytes,
            &options.limits,
        );
        let remedy = if projector.shared_response(unit, &selector) {
            "The description declares this media type for this status. Remove responseMedia to accept the declared media that share this output".into()
        } else {
            Message::from(
                "The description declares this media type for this status. Set responseMedia to ",
            )
            .value(quoted(&selector.canonical_with(|name| {
                selector.parameter(name).is_some_and(|v| !v.contains('*'))
            })))
            .fixed(" and check the operation's output")
        };
        (
            response::ResponseReason::ResponseMediaMismatch,
            remedy,
            Remedy::binding_data("/responseMedia").stated(),
        )
    }

    /// The outcome of a complete final response of `status`.
    fn conclude(
        &self,
        sent: &PreparedRequest,
        outcome: &Outcome,
        status: u16,
    ) -> Result<Option<JsonValue>, response::Unread> {
        let plan = self.plan.as_ref().expect("a prepared request's plan");
        let options = &self.provider.options;
        let content = || {
            if plan.prepared.kind == crate::Kind::OpenApi32
                && outcome.raw().is_some_and(|b| !b.is_empty())
                && outcome.headers().into_iter().flatten().any(|h| {
                    h.name().eq_ignore_ascii_case("content-type")
                        && std::str::from_utf8(h.value())
                            .ok()
                            .and_then(crate::media::Media::parse)
                            .is_some_and(|m| m.sequential())
                })
            {
                return Err(response::Unread::Unreadable(
                    "The received sequential Content-Type has no single output value mapping (OA32-021)".into(),
                    Remedy::service("the response Content-Type and content"),
                ));
            }
            response::content(
                outcome,
                status,
                self.head,
                plan.response_media.as_ref(),
                &options.limits,
                self.transport_report.has_invalid_content_coding(),
                |received| self.media_mismatch(plan, status, received),
            )
        };
        if (200..300).contains(&status) {
            let value = content()?;
            return match &plan.output {
                Some(output) => {
                    let headers = outcome
                        .headers()
                        .ok_or_else(InvocationError::execution_failed)?;
                    output.shape(headers, value).map(Some)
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
        if status == 401
            && self.hops != 0
            && sent.credential_schemes().len() < self.initial_credentials
        {
            // On the same origin only query credentials can disappear. Across
            // origins the redirect rules prevent sending any credential.
            let (detail, target) = if self.left_origin {
                (
                    "Credentials are not sent after a redirect to another origin (OA31-115). Use a binding for the redirect destination directly and supply credentials for that origin.",
                    "the redirect across origins",
                )
            } else {
                (
                    "Query credentials are not sent again after a redirect (OA31-115). Use a binding for the redirect destination directly, or ask the service to avoid the redirect when it requires a query credential.",
                    "the redirect that dropped the query credential",
                )
            };
            return Err(response::Unread::Status(
                detail.into(),
                Remedy::service(target).stated(),
            ));
        }
        let profile = plan.prepared.units[plan.unit].profile.as_ref().ok();
        Err(response::status_guidance(
            outcome, status, self.head, sent, profile,
        ))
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
                break Poll::Ready(Err(this.stop(refusal)));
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
                let facts = || {
                    response::ResponseDiagnostics::of(
                        &sent,
                        &outcome,
                        this.head,
                        this.provider.options.diagnostic_content_bytes,
                    )
                };
                let redirect_stop = match redirect::step(&sent, &outcome, &mut this.left_origin) {
                    Ok(next) => {
                        // Cancellation is checked between hops, before the transport is
                        // entered again.
                        if this.work.is_cancelled() {
                            break Poll::Ready(Err(InvocationError::cancelled()));
                        }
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
                        let mut why = OpenApiDiagnostic::failure(
                            Message::from("The response would require following more than ")
                                .value(maximum)
                                .fixed(if maximum == redirect::MAX {
                                    " redirects, the ceiling for following redirects (OA31-113). Shorten the service's redirect chain."
                                } else {
                                    " redirects, exceeding limits.redirects."
                                }),
                            if maximum == redirect::MAX {
                                Remedy::ruled_limit("OA31-113").stated()
                            } else {
                                Remedy::implementation_limit("limits.redirects")
                            },
                        );
                        why.limit = Some("limits.redirects");
                        why.cause = Some(Box::new(cause));
                        why.response = facts();
                        this.report(why);
                        break Poll::Ready(Err(InvocationError::execution_failed()));
                    }
                    Err(redirect::End::Failed(cause)) => {
                        if let Some(why) =
                            OpenApiDiagnostic::exchange(&outcome, cause, !this.unsafe_dispatched)
                        {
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
                match this.conclude(&sent, &outcome, status) {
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
            refusal: admit(&request).err(),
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
    pub fn preflight_details(
        &self,
        request: &BindingRequest,
        control: &CancellationToken,
    ) -> Result<Preflight, InvocationError> {
        match preflight(self, request, control) {
            Ok(()) => Ok(Preflight::Ready),
            Err(Stop::Refused(reason)) => Ok(Preflight::Refused(reason)),
            Err(Stop::Ended(error)) => match error.context_required() {
                Some(challenge) => Ok(Preflight::Challenge(challenge)),
                None => Err(error),
            },
        }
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
            Message::from("The binding's source has the kind ")
                .value(quoted(binding.source().kind()))
                .fixed(", which this provider does not implement; it implements ")
                .fixed(crate::KIND_31)
                .fixed(" and ")
                .fixed(crate::KIND_30)
                .fixed("."),
            crate::Remedy::implementation("the binding's kind"),
        )
    })?;
    let data = binding.data().ok_or_else(data_absent)?;
    BindingData::for_kind(data.view(), kind)
        .map(|_| ())
        .map_err(|unacted| unacted_refusal(data.view(), unacted))
}

/// The refusal of a binding with no data, which the kinds require.
fn data_absent() -> Stop {
    refused_because(
        "binding-data-invalid",
        "The binding has no data; the kind requires an object naming the target by path and method (OA31-024).".into(),
        Remedy::binding_data(""),
    )
}

/// The refusal of binding data a call cannot act on: data not valid under the kind, whose
/// message says which member is at fault, or data carrying a JSONata expression, whose
/// message names the members that carry one.
pub(crate) fn unacted_refusal(data: openbindings::JsonRef<'_>, unacted: Unacted) -> Stop {
    if let Unacted::Invalid(why, pointer) = unacted {
        return refused_because(
            "binding-data-invalid",
            Message::from("The binding data is not valid under the kind: ")
                .fixed(why)
                .fixed(" (OA31-024)."),
            Remedy::binding_data(pointer),
        );
    }
    let members: Vec<&str> = ["input", "output", "failure"]
        .into_iter()
        .filter(|member| {
            data.get(member)
                .is_some_and(|v| v.kind() == openbindings::JsonKind::String)
        })
        .collect();
    let input = members.contains(&"input");
    let output = members.contains(&"output");
    let (members, verb) = match members.as_slice() {
        [one] => (Message::from(*one), "is a JSONata expression"),
        [first, second] => (
            Message::from(*first).fixed(" and ").fixed(second),
            "are JSONata expressions",
        ),
        _ => (
            Message::from("input, output and failure"),
            "are JSONata expressions",
        ),
    };
    let mut message = Message::from("The binding's ")
        .part(&members)
        .fixed(" ")
        .fixed(verb)
        .fixed(", which this implementation does not evaluate, so it cannot act on the binding.");
    if input {
        message.push_str(r#" An input member map fills request slots from top-level members or constants and gathers remaining members with "*" (OA31-043)."#);
    }
    if output {
        message.push_str(r#" An output member map places the response value under a member, spreads an object's members with "*", and takes header members (OA31-045)."#);
    }
    if input || output {
        message.push_str(
            " A member map evaluates nothing, so it cannot unwrap a member or compute a value.",
        );
    }
    refused_because(
        unacted.reason(),
        message,
        if input && !output {
            Remedy::binding_data("/input")
        } else if output && !input {
            Remedy::binding_data("/output")
        } else {
            Remedy::implementation("JSONata expressions")
        },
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
    let needs_base_url = |message: &str, refused: &'static str| {
        if base_url {
            challenge::base_url(
                message,
                Remedy::context("/server/baseUrl").stated(),
                options.result_bytes,
            )
        } else {
            refused_because(
                "server-needs-base-url",
                Message::from(refused).fixed(" On a host that accepts it, supply an absolute HTTP(S) URL in context server.baseUrl."),
                Remedy::context("/server/baseUrl").stated(),
            )
        }
    };
    let (server, choice) = match server::choose(&profile.servers, supplied.server, base_url)? {
        server::Chosen::Server(server, choice) => (server, choice),
        server::Chosen::Ask(offered, kept) => {
            let declared: Vec<_> = offered.iter().map(|s| s.declared()).collect();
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
        server::Chosen::BaseUrl => return Err(needs_base_url(BASE, BASE_REFUSED)),
    };
    // One URL declared with different variables elects a server only when the supplied
    // variables make every declaration expand alike; otherwise the missing ones are asked
    // for, beside the ones already chosen.
    let undecided = server.undecided(&choice, options.limits.target_bytes)?;
    if !undecided.is_empty() {
        return Err(challenge::server(
            SERVER,
            Remedy::context("/server/variables").stated(),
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
    let destination = server.target(&choice, options.limits.target_bytes)?;
    // A server from a retrieved entry or a referenced resource goes only to the origin
    // of `location` as written unless context names the destination (OA31-094/095).
    if !server.admits_live(
        &choice,
        &destination,
        p.location_origin.as_deref(),
        p.retrieved,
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
    match crate::pull::explained(p, unit, code, control) {
        Ok((message, remedy)) => Refusal::new(code, message, remedy).with_class(failure.class),
        Err(_) if control.is_cancelled() => InvocationError::cancelled().into(),
        Err(_) => Refusal::new(
            code,
            crate::pull::profile_message(code).into(),
            crate::pull::profile_remedy(unit, code),
        )
        .with_class(failure.class),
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
    let target = (
        data.get("path").and_then(|v| v.as_str()).unwrap_or(""),
        data.get("method")
            .or_else(|| data.get("additionalMethod"))
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        data.get("additionalMethod").is_some(),
    );
    let p = provider
        .prepare_scope(source.kind(), source.data().as_ref(), Some(target), control)
        .map_err(|error| {
            if control.is_cancelled() {
                Stop::from(InvocationError::cancelled())
            } else {
                Refusal::new(
                    error.code(),
                    crate::description::source_message(&error),
                    error
                        .remedy()
                        .expect("a denied source has a remedy")
                        .clone()
                        .stated(),
                )
                .with_class(error.refusal_class)
                .with_limit(error.limit)
            }
        })?;
    let data = BindingData::for_kind(data.view(), p.graph.kind)
        .map_err(|unacted| unacted_refusal(data.view(), unacted))?;
    let target = p.selected_unit(data.path, data.method, data.additional);
    if data.additional
        && (target.is_none_or(|(_, u)| {
            u.profile
                .as_ref()
                .is_err_and(|f| f.code == "ambiguous-path-item-merge")
        }) || data.method == "CONNECT")
    {
        return Err(p.additional_method(data.path, data.method));
    }
    if target.is_none_or(|(_, unit)| unit.profile.is_err())
        && let Some(needs) = p.unread_path_item(data.path)
    {
        let (message, remedy) = crate::needs::bound_path_item(data.path, &needs);
        return Err(refused_because(
            crate::needs::PATH_ITEM_RESOURCE_MISSING,
            message,
            remedy,
        ));
    }
    let (unit_index, unit) = target.ok_or_else(|| {
        if let Some((message, remedy)) = p.missing_method(data.path, data.method) {
            return refused_because("target-absent", message, remedy);
        }
        refused_because(
            "target-absent",
            Message::from("The source has no operation at the binding's path ")
                .value(quoted(data.path))
                .fixed(" and method ")
                .value(data.method)
                .fixed("."),
            crate::Remedy::binding_data("/path"),
        )
    })?;
    let profile = unit
        .profile
        .as_ref()
        .map_err(|failure| unprofiled(&p, unit, failure, control))?;
    if let Some(failure) = &profile.server_failure
        && !(provider.options.caller_base_url
            && request
                .context
                .as_ref()
                .is_some_and(|context| context.value().value().at("/server/baseUrl").is_some()))
    {
        return Err(unprofiled(&p, unit, failure, control));
    }
    // Check the static slots and any media match already required by the declaration.
    if let Some((reason, said, remedy)) = data.unusable_because(profile) {
        return Err(refused_because(reason, said, remedy));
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
            "Context gives server.baseUrl, and this host accepts no base URL of the caller's own; name a declared server with server.url instead.".into(),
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
        .map_err(|failure| unprofiled(&p, unit, failure, control))?;
    // A member map's constants are in every call, so one a call refuses at step 3
    // refuses them all.
    let (emitted, mut totals) = constant_defects(&data, &p, profile, options, control)?;
    let supplied = Supplied::read(
        request.context.as_ref().map(|c| c.value().value()),
        options.context_bytes,
    )?;
    security::named_collides(profile, &supplied, &emitted)?;
    let Elected {
        destination,
        applied,
        ..
    } = destination(&p, profile, &supplied, options)?;
    // Every call counts the base URL with its values, as the constants are counted.
    totals.text(destination.base.len());
    totals.check(&options.limits)?;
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

fn acceptance(
    operation: &dynamic_openapi_client::Operation,
    data: &BindingData<'_>,
) -> Result<Option<Header>, Stop> {
    let selected = data.response_media.as_ref().map(|m| m.canonical());
    let failures: Vec<u16> = if data.failure.is_empty() {
        vec![]
    } else {
        (300..600)
            .filter(|&status| data.failure.iter().any(|f| f.matches(status)))
            .collect()
    };
    operation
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
    let data = binding_data(request)?;
    let (data, p, unit_index) = bound(provider, request, &data, control)?;
    let unit = &p.units[unit_index];
    let profile = unit
        .profile
        .as_ref()
        .map_err(|failure| unprofiled(&p, unit, failure, control))?;
    let prepare = || {
        // The native request, and every check that needs no context, come before any
        // challenge: a request that can be refused is refused, never challenged first.
        if !profile.shared_keys.is_empty() && value.is_some_and(JsonValue::has_duplicate_names) {
            return Err(crate::stop::refused_because(
                "input-duplicate-name",
                "The input repeats an object member. Send each member once.".into(),
                Remedy::input("").stated(),
            ));
        }
        let native = match data.input {
            Some(map) => {
                if !profile.unavailable.is_empty() {
                    let taken = crate::binding::mapped_members(map);
                    if !taken.rest {
                        for member in value.and_then(|v| v.view().members()).into_iter().flatten() {
                            if let Some(name) = member.name.as_str()
                                && !taken.names.contains(name)
                                && let Some(reason) = profile.unavailable("header", name)
                            {
                                return Err(crate::stop::refused_because(
                                    "input-member-unplaced",
                                    Message::from("The binding has no place for ")
                                        .value(quoted(name))
                                        .fixed(" because ")
                                        .fixed(reason)
                                        .fixed("."),
                                    Remedy::input(format!("/{}", request::pointer_token(name))),
                                ));
                            }
                        }
                    }
                }
                request::mapped(map, value, &options.limits)?
            }
            None => request::identity(value, &options.limits)?,
        };
        let input = unit.operation.request().cancellation(cancellation.clone());
        let (mut input, mut totals) = request::parameters(
            &native,
            profile,
            &options.limits,
            control,
            input,
            data.array_format,
        )?;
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
                    &data,
                    &options.limits,
                    Some(request),
                )
            })
            .transpose()?;
        // The client's totals over the call's values, so far as they are known before context:
        // the parameters, the body and the `Accept` line.
        if let Some((_, _, taken)) = &body {
            totals.add(*taken);
        }
        let accept = acceptance(&unit.operation, &data)?;
        if let Some(accept) = &accept {
            totals.text("Accept".len().saturating_add(accept.value().len()));
        }
        totals.check(&options.limits)?;
        // The context is admitted whole and checked before any member is used.
        let supplied = Supplied::read(
            request.context.as_ref().map(|c| c.value().value()),
            options.context_bytes,
        )?;
        // A chosen alternative whose credential would share a name only the input emits refuses
        // before its server or credential is asked for: election never depends on the input.
        let emitted = request::emitted(&native, profile);
        security::named_collides(profile, &supplied, &emitted)?;
        match body {
            Some((media, Sent::Json(body), _)) => input = input.media(media).json_exact(&body),
            Some((media, Sent::Octets(octets), _)) => input = input.media(media).raw_body(octets),
            Some((media, Sent::Fields(fields), _)) => {
                use dynamic_openapi_client::form::{FormField, Part};
                let choices = |name: &str| data.part_media.and_then(|p| p.get(name)?.as_str());
                let parts: Vec<_> = fields
                    .iter()
                    .map(|(name, value)| {
                        choices(name).and_then(|media| {
                            Some(
                                value
                                    .elements()?
                                    .filter(|v| {
                                        profile.kind == Kind::OpenApi32
                                            || v.kind()
                                                != dynamic_openapi_client::exact::ValueKind::Null
                                    })
                                    .map(|v| Part::value(v).media_type(media))
                                    .collect::<Vec<_>>(),
                            )
                        })
                    })
                    .collect();
                let fields = fields.iter().zip(&parts).map(|((name, value), parts)| {
                    let field = match (parts, choices(name)) {
                        (Some(items), _) => FormField::parts(name.as_str(), items),
                        (None, Some(media)) => FormField::part(
                            name.as_str(),
                            Part::value(value.clone()).media_type(media),
                        ),
                        _ => FormField::exact(name.as_str(), value.clone()),
                    };
                    let field = if profile.kind == Kind::OpenApi32 {
                        field.named_properties()
                    } else {
                        field
                    };
                    match crate::formats::get(data.array_format, "body", name) {
                        Some(format) => field.array_format(format),
                        None => field,
                    }
                });
                input = input.media(media).form_fields(fields);
            }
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
        if let Some(accept) = accept {
            input = input.header(accept);
        }
        let Elected {
            destination,
            applied,
            declared,
        } = match destination(&p, profile, &supplied, options) {
            Ok(server) => server,
            Err(stop) => {
                if matches!(&stop, Stop::Ended(error) if error.code() == "CONTEXT_REQUIRED")
                    && let Err(diagnostic) = input.base_url("https://preflight.invalid").prepare()
                    && input_refusal(&diagnostic, false)
                {
                    return Err(unbuildable(&diagnostic, &native, data.path));
                }
                return Err(stop);
            }
        };
        // The base URL counts too, and is known before any credential is asked for, as are the
        // scheme names and origin each credential adds and the values context already holds,
        // which the security selection counts. Past that only a credential value context does
        // not hold yet adds to the totals, and a refusal for it comes after the answer that
        // supplies it.
        totals.text(destination.base.len());
        totals.check(&options.limits)?;
        // The client compares concrete keys at each operation's declared servers. An
        // explicit base URL replaces those servers, including the alternatives.
        let template_path = data
            .path
            .split(['?', '#'])
            .next()
            .is_some_and(|path| path.contains('{'));
        let election = declared
            .filter(|_| template_path)
            .and_then(|(server, choice)| {
                let servers = unit.operation.inspect().servers?;
                let index = servers.elements()?.position(|entry| {
                    entry
                        .get("url")
                        .is_some_and(|v| v.as_str() == Some(server.url.as_str()))
                })?;
                Some((index, server, choice))
            });
        input = if let Some((index, server, choice)) = election {
            let mut selected = input.server(index);
            for (name, value) in choice.used(server) {
                if let Some(text) = value.as_str() {
                    selected = selected.server_variable(name, text);
                }
            }
            selected
        } else {
            input.base_url(&destination.base)
        };
        let selected = security::select(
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
        );
        let selected = match selected {
            Ok(selected) => selected,
            Err(stop) => {
                if matches!(&stop, Stop::Ended(error) if error.code() == "CONTEXT_REQUIRED")
                    && let Err(error) = input.prepare()
                    && input_refusal(&error, true)
                {
                    // A credential cannot repair a path that selects another operation.
                    return Err(unbuildable(&error, &native, data.path));
                }
                return Err(stop);
            }
        };
        input = selected.apply(input);
        // The client refuses a request it cannot build within its limits or from what it was
        // given.
        let prepared = dynamic_openapi_client::advanced::prepare(input)
            .0
            .map_err(|diagnostic| unbuildable(&diagnostic, &native, data.path))?;
        // A header parameter is one field line whose value is visible US-ASCII, space and tab,
        // not beginning or ending with space or tab.
        if let Some(header) = prepared.headers().iter().find(|h| {
            profile.declares("header", h.name()) && !request::ascii_field_value(h.value())
        }) {
            let lower = header.name().to_ascii_lowercase();
            let name = profile.declared_name("header", &lower);
            return Err(request::value_problem(
            "header",
            name,
            "a header carries only a field value: visible US-ASCII characters, space and tab, not beginning or ending with space or tab (OA31-071)".into(),
            native.parameter_remedy("header", Some(name)),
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
        Ok((prepared, reauthentication))
    };
    let (prepared, reauthentication) =
        prepare().map_err(|stop| request::protect_credentials(stop, data.input, value, profile))?;
    Ok((
        prepared,
        Plan {
            prepared: p,
            unit: unit_index,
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
    data: &BindingData<'p>,
    limits: &dynamic_openapi_client::Limits,
    invocation: Option<&BindingRequest>,
) -> Result<(Cow<'p, str>, Sent, request::Totals), Stop> {
    if profile.trace {
        return Err(refused_because(
            analysis::TRACE_UNSENDABLE,
            Message::from(
                "A TRACE request carries no content (OA31-109), and the request gives a body; leave it out.",
            ),
            match at {
                Some(at) => Remedy::input(at.to_owned()),
                None => Remedy::binding_data("/input/body/const"),
            }
            .stated(),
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
    let media = data.media;
    if let Some((cause, remedy)) = declared.excluded_choice(media, profile.body_required) {
        return Err(crate::stop::classified(
            "body-unsendable",
            cause,
            crate::RefusalClass::Excluded,
            remedy,
        ));
    }
    let (sent, mut form) = declared.elect(media).ok_or_else(|| {
        // An invalid declaration or a mismatched binding selector is unusable.
        // Without a selector, a supplied body can require a choice (OA31-033).
        let class = if declared.unusable() || media.is_some() {
            crate::RefusalClass::Unusable
        } else if declared.all_media_unreadable() {
            crate::RefusalClass::NotSupported
        } else {
            crate::RefusalClass::CannotBeSent
        };
        let media_remedy = if declared.unusable() {
            Remedy::description("/requestBody/content")
        } else if declared.all_media_unreadable() {
            Remedy::implementation("the declared request media")
        } else if media.is_none() {
            Remedy::binding_data("/media").stated()
        } else {
            Remedy::binding_data("/media")
        };
        crate::stop::classified(
            "request-media-unchosen",
            declared.unchosen(media),
            class,
            media_remedy,
        )
    })?;
    // A media type the client's parser cannot read, such as `application/x*y`, which RFC
    // 9110 admits, is this implementation's limit.
    let parsed = request_media(sent)?;
    let multipart = parsed.is("multipart", "form-data");
    if body.view().kind() != openbindings::JsonKind::Object
        && let Some((sentence, remedy)) =
            declared.non_object_form_choice(media, profile.body_required, || match at {
                Some(at) => Remedy::input(at.to_owned()),
                None => Remedy::binding_data("/input/body/const"),
            })
    {
        return Err(crate::stop::classified(
            "body-unsendable",
            sentence,
            crate::RefusalClass::CannotBeSent,
            remedy,
        ));
    }
    if (multipart || parsed.row() == crate::media::Row::Form)
        && let Some((sentence, remedy)) = crate::form::malformed_content_type(form, multipart)
    {
        return Err(crate::stop::classified(
            "body-unsendable",
            sentence,
            crate::RefusalClass::Unusable,
            remedy,
        ));
    }
    if let Some(parts) = data.part_media {
        for part in parts.members().into_iter().flatten() {
            let name = part.name.as_str().expect("validated partMedia name");
            let choice = part.value.as_str().expect("validated partMedia value");
            crate::form::check_part_media(form, multipart, name, choice).map_err(|why| {
                refused_because(
                    "part-media-unmatched",
                    why,
                    crate::Remedy::binding_data(format!(
                        "/partMedia/{}",
                        request::pointer_token(name)
                    )),
                )
            })?;
        }
        form.part_media = Some(parts);
        // When the fallback writer is needed, it must frame the selected spelling.
        form.adapter_framed |= parts
            .members()
            .is_some_and(|mut parts| parts.next().is_some());
    }
    // A form body whose member has a property schema of another dialect than OAS's own or
    // JSON Schema 2020-12 is unusable (OA31-079).
    if let Some(issue) = form
        .schema_issue
        .filter(|issue| issue.reason == crate::pull::BODY_DIALECT)
        && (parsed.row() == crate::media::Row::Form || parsed.is("multipart", "form-data"))
    {
        return Err(refused_because(
            crate::pull::BODY_DIALECT,
            issue.message.clone(),
            issue.remedy.clone(),
        ));
    }
    // A string or member name holding an unpaired surrogate cannot be sent under any media
    // type (OA31-053), whatever the media's own serializer would do with it.
    if !request::decodes(body.view()) {
        return Err(crate::stop::classified(
            "body-unsendable",
            unsendable_message(
                sent,
                at,
                profile.body_required,
                &crate::content::Unsendable::body(request::SURROGATE),
            ),
            crate::RefusalClass::CannotBeSent,
            body_remedy(at, &crate::content::Unsendable::body(request::SURROGATE)),
        ));
    }
    let unsendable = |why: crate::content::Unsendable| {
        let mut remedy = body_remedy(at, &why);
        let mut message = unsendable_message(sent, at, profile.body_required, &why);
        if body
            .view()
            .as_str()
            .is_some_and(|text| !text.is_ascii() && text.len() <= limits.body_bytes)
            && !crate::content::unlabelled_utf8(&parsed)
            && let Some(media) = declared.utf8_text(data.media, &parsed)
        {
            remedy = Remedy::binding_data("/media").stated();
            message.push(
                &Message::from(" Set the binding's media to ")
                    .value(quoted(&media))
                    .fixed(" to send this text."),
            );
        }
        if parsed.row() == crate::media::Row::Text
            && body.view().as_str().is_none()
            && let Some(request) = invocation
            && let Some(binding) = request.interface.binding(&request.binding)
            && let Some((advice, action)) =
                text_body_repair(&binding, data, declared, limits.reference_steps)
        {
            message.push(&advice);
            remedy = action;
        }
        let stop = crate::stop::classified("body-unsendable", message, why.reason.class, remedy);
        stop.with_limit(why.reason.limit)
    };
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
        let mut totals = request::Totals::default();
        totals.text(sent.len());
        for (name, value) in &fields {
            totals.text(name.len());
            totals.value(value);
        }
        return Ok((Cow::Borrowed(sent), Sent::Fields(fields), totals));
    }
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
            let value = exact_request_json(body.text(), limits)
                .map_err(|why| unsendable(crate::content::Unsendable::body(why)))?;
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

/// Explain how to change representation when the held operation rules out string input.
fn text_body_repair(
    binding: &openbindings::Binding,
    data: &BindingData<'_>,
    declared: &crate::media::RequestMedia,
    reference_steps: usize,
) -> Option<(Message, Remedy)> {
    let operation = binding.operation();
    let input = operation.input()?;
    let document = input.document().document().value();
    let schema = input.json();
    let input = local_body_schema(schema.view(), document, reference_steps);
    let member = match data.input {
        Some(map) => match crate::binding::Slot::read(map.get("body")?, true)? {
            crate::binding::Slot::Member(name) => name,
            _ => return None,
        },
        None => "body",
    };
    let body = local_body_schema(
        input.get("properties")?.get(member)?,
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
    let mut message =
        Message::from(" The operation's input schema excludes a string for this body.");
    let remedy = if let Some(media) = declared.usable_media(Some(crate::media::Row::Json)) {
        message = message
            .fixed(" Set the binding's media to ")
            .value(quoted(media))
            .fixed(" to send the value as JSON.");
        Remedy::binding_data("/media")
    } else {
        Remedy::obi_document(format!(
            "/operations/{}/input",
            request::pointer_token(operation.key())
        ))
    };
    message = if data.input.is_some() {
        message
            .fixed(" A pull of the source proposes string input for binding ")
            .value(quoted(binding.key()))
            .fixed(".")
    } else {
        message.fixed(" To use the text media, change the operation's input schema to admit a string in body and supply a string.")
    };
    Some((message, remedy.stated()))
}

/// Follow the document-local schema references used by pull to name a held body.
fn local_body_schema<'a>(
    mut schema: openbindings::JsonRef<'a>,
    document: &'a JsonValue,
    reference_steps: usize,
) -> openbindings::JsonRef<'a> {
    let mut seen = std::collections::BTreeSet::new();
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
        if !reference.starts_with('#') || !seen.insert(reference) {
            break;
        }
        let Some(target) = fluent_uri::UriRef::parse(reference)
            .ok()
            .and_then(|uri| uri.fragment()?.decode().to_string().ok())
            .filter(|pointer| pointer.starts_with("/schemas/"))
            .and_then(|pointer| document.at(&pointer))
        else {
            break;
        };
        schema = target;
    }
    schema
}

fn request_media(sent: &str) -> Result<crate::media::Media, Stop> {
    crate::media::Media::parse(sent)
        .filter(crate::media::Media::client_reads)
        .ok_or_else(|| {
            let cause = if sent.contains('*') {
                " contains a literal asterisk the request writer cannot carry."
            } else {
                " does not parse as an admitted request media type."
            };
            refused_because(
                "request-media-unimplemented",
                Message::from("The request media ")
                    .value(quoted(sent))
                    .fixed(cause)
                    .fixed(" Name another concrete type the description admits in the binding's media."),
                Remedy::binding_data("/media").stated(),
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
            Message::from("the request representation contains malformed JSON: ")
                .value(&diagnostic)
                .into()
        }
    })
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
    let remedy = match at {
        Some(at) => Remedy::input(format!("{at}{member}")),
        None => Remedy::binding_data(format!("/input/body/const{member}")),
    };
    if matches!(why.subject, BodySubject::EmptyMultipart)
        || why.reason.remedy.as_deref().is_some_and(Remedy::is_stated)
    {
        remedy.stated()
    } else {
        remedy
    }
}

/// What a `body-unsendable` refusal says: where the body, or the body member that caused it,
/// is in the input value, or that it is the binding's literal, then the media type it cannot
/// be sent as and why. A pointer names where a value is, never the value.
fn unsendable_message(
    sent: &str,
    at: Option<&str>,
    required: bool,
    why: &crate::content::Unsendable,
) -> Message {
    use crate::content::BodySubject;
    let member = match &why.subject {
        BodySubject::Member(name) => Some(format!("/{}", request::pointer_token(name))),
        _ => None,
    };
    let what = match (at, &member) {
        (Some(at), Some(member)) => Message::from("The body member at ").value(at).value(member),
        (Some(""), None) => "The body, the input members no other slot names,".into(),
        (Some(at), None) => Message::from("The body at ").value(at),
        (None, Some(member)) => Message::from("The body member at ")
            .value(member)
            .fixed(" of the binding's literal body"),
        (None, None) => "The binding's literal body".into(),
    };
    let mut message = Message::default()
        .part(&what)
        .fixed(" cannot be sent as ")
        .value(sent)
        .fixed(if why.reason.message.starts_with("The ") {
            ". "
        } else {
            ": "
        })
        .part(&why.reason.message);
    if !why.reason.message.ends_with('.') {
        message.push_str(".");
    }
    if matches!(why.subject, BodySubject::EmptyMultipart) {
        match at {
            None => message.push_str(
                " Change the binding's constant body to supply a member that produces a part.",
            ),
            Some("") => message.push_str(
                " Supply an input member that produces a part and is not named by another slot.",
            ),
            Some(at) if !required => message.push(
                &Message::from(" Supply a member that produces a part, or leave out ")
                    .value(at)
                    .fixed(" if the operation's input allows it."),
            ),
            Some(_) => message.push_str(" Supply a member that produces a part."),
        }
    }
    message
}

/// What every call of a binding meets at step 3, whatever its input: its member map's
/// constants checked and serialized as a call checks them, a templated path they alone
/// expand to a concrete Paths key, a constant body's content, and the client's totals over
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
            let mut totals = request::constants(&constants, profile, &options.limits, control)?;
            if let Some(body) = &constants.body {
                totals.add(content(body, None, profile, data, &options.limits, None)?.2);
            }
            (request::emitted(&constants, profile), totals)
        }
        None => (
            security::SuppliedFields {
                keys: profile.fixed_keys.clone(),
                ..Default::default()
            },
            request::Totals::default(),
        ),
    };
    let accept = p
        .selected_unit(data.path, data.method, data.additional)
        .map(|(_, unit)| acceptance(&unit.operation, data))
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

/// The refusal of a request the client cannot build from what it was given, saying what
/// the client reports and the setting that would admit it, when one would. It names no value.
fn unbuildable(
    diagnostic: &dynamic_openapi_client::Diagnostic,
    native: &request::Native<'_>,
    path: &str,
) -> Stop {
    use crate::diagnostics::DiagnosticContext;
    use dynamic_openapi_client::ParameterLocation;
    if let Some(crate::diagnostics::DiagnosticReason::ConcretePath { template, concrete }) =
        diagnostic.reason()
    {
        return crate::stop::refused_because(
            "path-concrete-collision",
            Message::from("The binding's path ").value(quoted(template))
                .fixed(" expands, with the input's values, to the path of the Paths key ")
                .value(quoted(concrete)).fixed(", which has no templates and which OAS matches first, so it cannot be sent (OA31-092)."),
            native.parameter_remedy("path", None),
        );
    }
    use crate::diagnostics::DiagnosticReason;
    if matches!(
        diagnostic.reason(),
        Some(DiagnosticReason::Form(
            dynamic_openapi_client::form::FormReason::ConflictingEncodings
        ))
    ) {
        return crate::stop::classified(
            "request-unbuildable",
            Message::from(
                "The form declares both named and positional Encoding Objects (OA32-026).",
            ),
            crate::RefusalClass::Unusable,
            Remedy::description(
                diagnostic
                    .location()
                    .map(|l| l.pointer.clone())
                    .unwrap_or_default(),
            ),
        );
    }
    if let Some(DiagnosticReason::ParameterNameCollision { first, second }) = diagnostic.reason() {
        let location = if diagnostic.code() == crate::diagnostics::Code::InvalidQuery {
            "query"
        } else {
            "cookie"
        };
        return crate::stop::classified(
            "parameter-unsendable",
            Message::from("The ")
                .value(location)
                .fixed(" parameters ")
                .value(quoted(first))
                .fixed(" and ")
                .value(quoted(second))
                .fixed(" emit the same name. Two parameters cannot supply one name (OA32-033)."),
            crate::RefusalClass::CannotBeSent,
            native.parameter_remedy(location, Some(second)),
        );
    }
    if let Some(DiagnosticContext::FormField { name, .. }) = diagnostic.context()
        && matches!(
            diagnostic.reason(),
            Some(DiagnosticReason::Schema(
                dynamic_openapi_client::schema::SchemaReason::ConflictingFacts
            ))
        )
    {
        let at = diagnostic
            .location()
            .map(|v| v.pointer.clone())
            .unwrap_or_default();
        return crate::stop::classified("body-unsendable",Message::from("The applicable schemas give conflicting serialization declarations for the form member ").value(quoted(name)).fixed(" (OA32-020)."),crate::RefusalClass::Unusable,Remedy::description(at));
    }
    if let Some(DiagnosticContext::FormField { name, .. }) = diagnostic.context()
        && matches!(
            diagnostic.reason(),
            Some(DiagnosticReason::Form(
                dynamic_openapi_client::form::FormReason::DynamicField
            ))
        )
    {
        let token = request::pointer_token(name);
        let remedy = native.body_at.as_ref().map_or_else(
            || Remedy::binding_data(format!("/input/body/const/{token}")),
            |at| Remedy::input(format!("{at}/{token}")),
        );
        return crate::stop::classified("body-unsendable",Message::from("The form member ").value(quoted(name)).fixed(" depends on a patternProperties or additionalProperties schema for its representation (OA32-020). Omit the member or declare its exact representation."),crate::RefusalClass::Excluded,remedy);
    }
    if let Some(DiagnosticContext::FormField { name, item, .. }) = diagnostic.context()
        && matches!(
            diagnostic.reason(),
            Some(
                crate::diagnostics::DiagnosticReason::Form(
                    dynamic_openapi_client::form::FormReason::ValueShape
                        | dynamic_openapi_client::form::FormReason::ItemPair
                ) | crate::diagnostics::DiagnosticReason::UnsupportedStyleValue
            )
        )
    {
        let pointer = format!(
            "/{}{}",
            request::pointer_token(name),
            item.map_or(String::new(), |n| format!("/{n}"))
        );
        let remedy = match &native.body_at {
            Some(at) => Remedy::input(format!("{at}{pointer}")),
            None => Remedy::binding_data(format!("/input/body/const{pointer}")),
        };
        if matches!(
            diagnostic.reason(),
            Some(DiagnosticReason::UnsupportedStyleValue)
        ) {
            return crate::stop::classified(
                "body-unsendable",
                Message::from("The form member ").value(quoted(name)).fixed(
                    " has no serialization under its selected style and array format (OA31-059).",
                ),
                crate::RefusalClass::CannotBeSent,
                remedy,
            );
        }
        if matches!(
            diagnostic.reason(),
            Some(DiagnosticReason::Form(
                dynamic_openapi_client::form::FormReason::ItemPair
            ))
        ) {
            return crate::stop::classified("body-unsendable", Message::from("The form member ").value(quoted(name)).fixed(" cannot carry this value. A styled array item must yield one pair with the original name (OA32-030)."), crate::RefusalClass::CannotBeSent, remedy);
        }
        return crate::stop::classified("body-unsendable", Message::from("The form member ").value(quoted(name)).fixed(" has a value its declared representation cannot carry. For a non-identity content coding, supply the encoded string (OA31-084, OA30-019)."), crate::RefusalClass::CannotBeSent, remedy);
    }
    if diagnostic.code() == crate::diagnostics::Code::InvalidDestination
        && matches!(
            diagnostic.context(),
            Some(DiagnosticContext::PreparedRequest)
        )
        && diagnostic.reason().is_none()
    {
        return refused_because("path-dot-segment", Message::from("The path ").value(quoted(path)).fixed(" expands, with the values given, to a path with a . or .. segment, which would be removed, so it cannot be sent (OA31-068)."), native.parameter_remedy("path", None));
    }
    if matches!(
        diagnostic.reason(),
        Some(crate::diagnostics::DiagnosticReason::AmbiguousStyleDelimiter)
    ) && let Some(DiagnosticContext::Parameter {
        location: ParameterLocation::Path,
        name,
        ..
    }) = diagnostic.context()
    {
        return request::value_problem(
            "path",
            name,
            crate::content::ValueProblem::delimiter(
                "under the exploded label style, an item or member holding . reads as its delimiter",
            ),
            native.parameter_remedy("path", Some(name)),
        );
    }
    if let Some(crate::diagnostics::DiagnosticReason::ConflictingCredentials { first, second }) =
        diagnostic.reason()
    {
        return refused_because(
            "credential-collision",
            Message::from("The elected credential group holds different values under ")
                .value(quoted(first))
                .fixed(" and ")
                .value(quoted(second))
                .fixed(" (OA31-098)."),
            Remedy::context("/credentials"),
        );
    }
    if let Some(crate::diagnostics::DiagnosticReason::ArrayFormatRequired { field }) =
        diagnostic.reason()
    {
        let location = match diagnostic.context() {
            Some(DiagnosticContext::Parameter {
                location: ParameterLocation::QueryString,
                ..
            }) => "querystring",
            Some(DiagnosticContext::Parameter { .. }) => "query",
            _ => "body",
        };
        let (message, remedy) = crate::formats::missing(
            location,
            field,
            dynamic_openapi_client::ArrayFormat::Brackets,
        );
        return crate::stop::refused_because("array-format-required", message, remedy);
    }
    let class = if diagnostic.code() == crate::diagnostics::Code::InvalidHeader
        && matches!(
            diagnostic.context(),
            Some(DiagnosticContext::Parameter {
                location: ParameterLocation::Cookie,
                ..
            })
        ) {
        Some(crate::RefusalClass::CannotBeSent)
    } else {
        unbuildable_class(diagnostic.code(), diagnostic.reason())
    };
    let remedy = match diagnostic.context() {
        Some(DiagnosticContext::Parameter { location, name, .. })
            if matches!(class, Some(crate::RefusalClass::CannotBeSent))
                || diagnostic.code() == crate::diagnostics::Code::UnsupportedValue =>
        {
            let location = match location {
                ParameterLocation::QueryString => "querystring",
                ParameterLocation::Path => "path",
                ParameterLocation::Query => "query",
                ParameterLocation::Header => "header",
                ParameterLocation::Cookie => "cookie",
            };
            native.parameter_remedy(location, Some(name))
        }
        _ => crate::diagnostic::preparation_remedy(diagnostic),
    };
    unbuildable_refusal(diagnostic, class, remedy)
}

fn unbuildable_refusal(
    diagnostic: &dynamic_openapi_client::Diagnostic,
    class: Option<crate::RefusalClass>,
    remedy: Remedy,
) -> Stop {
    Refusal::new(
        "request-unbuildable",
        Message::from("Request preparation stopped: ")
            .value(diagnostic)
            .fixed("."),
        remedy,
    )
    .with_class(class)
    .with_limit(crate::diagnostic::client_limit(diagnostic))
}

fn unbuildable_class(
    code: crate::diagnostics::Code,
    reason: Option<&crate::diagnostics::DiagnosticReason>,
) -> Option<crate::RefusalClass> {
    use crate::RefusalClass::*;
    use crate::diagnostics::{Code, DiagnosticReason};
    use dynamic_openapi_client::form::FormReason;
    match (code, reason) {
        (
            _,
            Some(
                DiagnosticReason::UnsupportedStyleCombination
                | DiagnosticReason::Form(FormReason::PartMediaRequired),
            ),
        ) => Some(Excluded),
        (_, Some(DiagnosticReason::UnsupportedStyleValue)) => Some(CannotBeSent),
        (Code::InvalidDeclaration, Some(DiagnosticReason::Form(FormReason::UnsupportedCoding))) => {
            Some(Unusable)
        }
        (_, Some(DiagnosticReason::Form(FormReason::PartMediaMismatch))) => Some(Unusable),
        (
            _,
            Some(DiagnosticReason::Form(
                FormReason::EmptyMultipart
                | FormReason::DuplicateField
                | FormReason::UnknownField
                | FormReason::ValueShape,
            )),
        ) => Some(CannotBeSent),
        (
            _,
            Some(
                DiagnosticReason::AmbiguousStyleDelimiter
                | DiagnosticReason::UnknownParameter
                | DiagnosticReason::DuplicateParameter
                | DiagnosticReason::MissingParameterValueDescription,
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
        // a limitation of its writer. They do not identify one OA31-135 cause.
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
            "The target URL the client built for these values is one the URL parser would still change, so hosts would not all send it alike and it cannot be sent (OA31-091).".into(),
            native.parameter_remedy("path", None),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_native() -> request::Native<'static> {
        request::identity(None, &crate::Limits::default()).unwrap()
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
        assert!(media.sentence().contains("literal asterisk"));

        let problem =
            exact_request_json("{", &dynamic_openapi_client::Limits::default()).unwrap_err();
        assert!(problem.message.contains("malformed JSON"));
        let action = body_remedy(Some("/request"), &crate::content::Unsendable::body(problem));
        assert_eq!((action.kind(), action.target()), ("input", "/request"));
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
                Excluded,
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
        assert_eq!(crate::test_reason::refusal_values(&why), ["/path"]);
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
            [diagnostic.to_string().as_str(), "/server/variables/zone"]
        );
    }
}
