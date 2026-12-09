//! Following redirects. The client's step derives the request that follows a redirect,
//! applying the method, content, credential and downgrade rules and the chain limit
//! (`Limits::redirects`, 20 by default and never more than [`MAX`]). The adapter sends that
//! request through the same `Transport::execute` as a separate call. This module tracks
//! the kinds' origin history and maps the client's answer onto the kinds' outcomes.
//!
//! The kinds decide whether a redirect is followed before its ceiling applies (OA31-113):
//! a `Location` that is not a URI reference, or that resolves to a URL that cannot be sent
//! (OA31-093: the URL Standard's parser rejects it, its scheme is not `http` or `https`, it
//! holds userinfo, or its serialization is not an RFC 3986 URI), and a redirect from
//! `https` to `http`, leave the 3xx as the final response. This module classifies those with
//! the kinds' URL rules before asking the client's step, so neither a ceiling nor the
//! client's own reading of a URL changes the outcome.
use crate::{Message, Remedy};
use dynamic_openapi_client::{
    Outcome,
    diagnostics::{Code, DiagnosticReason, LimitKind, RedirectRefusal},
    transport::{BodyState, DispatchEvidence, HeaderDelivery, PreparedRequest},
    uri,
};

/// The most redirects the kinds follow in one invocation, the Fetch standard's limit. A
/// host's lower `Limits::redirects` still applies; a higher one is held here.
pub(crate) const MAX: usize = 20;

/// How a received outcome ends the chain of requests when no redirect is followed.
pub(crate) enum End {
    /// The outcome is the final response, read under the response rules.
    Final,
    Stopped {
        origin: Option<String>,
        reason: Message,
        remedy: Remedy,
        cause: Option<Box<dynamic_openapi_client::Diagnostic>>,
    },
    Limit(usize, dynamic_openapi_client::Diagnostic),
    /// The invocation completes unsuccessfully with no value.
    Failed(Option<dynamic_openapi_client::Diagnostic>),
}

/// The request that follows `outcome`, which `sent` produced, or how the chain ends.
pub(crate) fn step(
    sent: &PreparedRequest,
    outcome: &Outcome,
    left_origin: &mut bool,
) -> Result<PreparedRequest, End> {
    // Only a hop the host received completely can lead to another. A reported transport
    // failure or a truncated body makes the invocation unsuccessful before a next request
    // is derived, whatever the headers say; a final response is refused alike when read.
    if outcome.error().is_some()
        || outcome.dispatch() != DispatchEvidence::Dispatched
        || outcome.body_state() != Some(BodyState::Complete)
    {
        return Err(End::Failed(None));
    }
    if let Some(stop) = unfollowable(sent, outcome) {
        return Err(stop);
    }
    let next = match sent.follow_redirect(outcome) {
        Ok(Some(next)) => next,
        // No response, a status that is not a redirect to follow (300, 304 and 305
        // included), or no `Location`.
        Ok(None) => return Err(End::Final),
        // The client enforces the credential's origin grant. Its refusal leaves the
        // 3xx available as the final response (decision panel item 46).
        Err(refusal) if refusal.code() == Code::CredentialOrigin => {
            let origin = outcome
                .headers()
                .into_iter()
                .flatten()
                .find(|h| h.name().eq_ignore_ascii_case("location"))
                .and_then(|h| std::str::from_utf8(h.value()).ok())
                .and_then(|reference| next_target(reference, sent.target()))
                .map(|url| url.origin().ascii_serialization());
            return Err(origin.map_or(End::Final, |origin| {
                credential_stop(origin, Some(Box::new(refusal)))
            }));
        }
        Err(refusal) => {
            return Err(match refusal.reason() {
                Some(DiagnosticReason::Limit {
                    kind: LimitKind::Redirects,
                    maximum,
                    ..
                }) => End::Limit(*maximum, refusal),
                Some(DiagnosticReason::Redirect(
                    RedirectRefusal::Downgrade | RedirectRefusal::Location,
                )) => End::Final,
                // Beyond the limit, an opaque redirect, or unusable host evidence.
                _ => End::Failed(Some(refusal)),
            });
        }
    };
    let origin =
        |request: &PreparedRequest| uri::origin(request.target()).map_err(|_| End::Failed(None));
    *left_origin = *left_origin || origin(sent)? != origin(&next)?;
    // Under OA31-115 the invocation cannot resume carrying a credential once it has
    // left the destination origin. The client identifies the applied credentials that
    // Location repeats, including a query credential on a return to its allowed origin.
    if *left_origin && !next.credential_schemes().is_empty() {
        let target = url::Url::parse(next.target()).ok();
        return Err(target.map_or(End::Final, |u| {
            credential_stop(u.origin().ascii_serialization(), None)
        }));
    }
    Ok(next)
}

/// Whether `outcome` is a redirect the kinds do not follow, its 3xx the final response: one
/// `Location` field that is not a URI reference or resolves to a URL that cannot be sent,
/// or a redirect from `https` to `http`. The client handles status eligibility, incomplete
/// header evidence, and absent or repeated `Location` fields.
fn unfollowable(sent: &PreparedRequest, outcome: &Outcome) -> Option<End> {
    let (Some(status), Some(headers)) = (outcome.status(), outcome.headers()) else {
        return None;
    };
    if !matches!(status, 301 | 302 | 303 | 307 | 308)
        || outcome.header_delivery() != Some(HeaderDelivery::Complete)
        || outcome.omitted_header_lines() != Some(0)
    {
        return None;
    }
    let mut locations = headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("location"));
    let (Some(location), None) = (locations.next(), locations.next()) else {
        return None;
    };
    let reference = std::str::from_utf8(location.value()).ok();
    if let Some(next) = reference.and_then(|r| next_target(r, sent.target()))
        && !(sent.target().starts_with("https:") && next.scheme() == "http")
    {
        return None;
    }
    // The URL parser is used only to describe the stop. Only a tuple origin can be shown.
    let target = reference.and_then(|r| url::Url::parse(sent.target()).ok()?.join(r).ok());
    let origin = target.as_ref().and_then(|u| match u.origin() {
        origin @ url::Origin::Tuple(..) => Some(origin.ascii_serialization()),
        _ => None,
    });
    let reason = match target.as_ref() {
        _ if reference.is_some_and(|s| s.contains('\\')) => "Location contains a backslash".into(),
        Some(u) if !matches!(u.scheme(), "http" | "https") => Message::from("Location uses the ")
            .value(u.scheme())
            .fixed(" scheme"),
        Some(u) if !u.username().is_empty() || u.password().is_some() => {
            "Location contains userinfo".into()
        }
        Some(u) if sent.target().starts_with("https:") && u.scheme() == "http" => {
            "Location changes HTTPS to HTTP".into()
        }
        _ => "Location does not resolve to a sendable URI".into(),
    };
    Some(End::Stopped {
        origin,
        reason: Message::from("The redirect was not followed because ")
            .part(&reason)
            .fixed(" (OA31-113)."),
        remedy: Remedy::service("the Location response field"),
        cause: None,
    })
}

fn credential_stop(origin: String, cause: Option<Box<dynamic_openapi_client::Diagnostic>>) -> End {
    End::Stopped { origin: Some(origin), cause, remedy: Remedy::service("the redirect across origins"), reason: "Following the redirect would carry a credential after leaving the destination origin (OA31-115).".into() }
}

/// The URL a `Location` reference leads to: resolved against the target URL of the request
/// it answers (RFC 3986 section 5.2), without its fragment. `None` when it cannot be sent
/// (OA31-093).
fn next_target(reference: &str, target: &str) -> Option<url::Url> {
    let resolved = uri::resolve(reference, target).ok()?;
    let resolved = resolved
        .split_once('#')
        .map_or(resolved.as_str(), |(url, _)| url);
    let url = url::Url::parse(resolved).ok()?;
    let sendable = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && fluent_uri::Uri::parse(url.as_str()).is_ok();
    sendable.then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dynamic_openapi_client::{
        Cancellation, Document, Header, Limits,
        transport::{
            BodyState, HeaderDelivery, HostCapabilities, Provenance, ResponseInput,
            TransportResult, UploadState,
        },
    };

    fn request(server: &str, limits: Limits) -> PreparedRequest {
        let text = format!(
            r#"{{"openapi":"3.1.2","info":{{"title":"Redirects","version":"1"}},"servers":[{{"url":"{server}"}}],"paths":{{"/x":{{"get":{{"responses":{{"200":{{"description":"ok"}}}}}}}}}}}}"#
        );
        let document = Document::parse(text.as_bytes(), None, limits).unwrap();
        document
            .operations()
            .next()
            .unwrap()
            .request()
            .prepare()
            .unwrap()
    }

    async fn outcome(
        sent: &PreparedRequest,
        status: u16,
        location: Option<&str>,
        delivery: HeaderDelivery,
        opaque: bool,
    ) -> Outcome {
        let location = location.map(str::to_owned);
        sent.invoke(
            Cancellation::default(),
            &HostCapabilities::programmable(),
            move |_, _| async move {
                let headers = location
                    .map(|l| vec![Header::new("location", l)])
                    .unwrap_or_default();
                let mut response = ResponseInput::new(
                    status,
                    headers,
                    std::sync::Arc::from([]),
                    BodyState::Complete,
                    Provenance::Wire,
                );
                response.header_delivery = delivery;
                response.opaque_redirect = opaque;
                TransportResult {
                    response: Some(response),
                    upload: UploadState::Complete,
                    error_detail: None,
                }
            },
        )
        .await
    }

    fn name(step: &Result<PreparedRequest, End>) -> &'static str {
        match step {
            Ok(_) => "follow",
            Err(End::Final | End::Stopped { .. }) => "final",
            Err(End::Failed(_) | End::Limit(..)) => "failed",
        }
    }

    #[tokio::test]
    async fn each_answer_of_the_client_step_maps_to_one_outcome() {
        let complete = HeaderDelivery::Complete;
        let https = request("https://api.example.test", Limits::default());
        let http = request("http://api.example.test", Limits::default());
        let none = request(
            "https://api.example.test",
            Limits {
                redirects: 0,
                ..Limits::default()
            },
        );
        for (sent, status, location, delivery, opaque, expected) in [
            (&https, 302, Some("/y"), complete, false, "follow"),
            (
                &http,
                307,
                Some("https://api.example.test/y"),
                complete,
                false,
                "follow",
            ),
            (&https, 200, None, complete, false, "final"),
            (&https, 302, None, complete, false, "final"),
            (&https, 300, Some("/y"), complete, false, "final"),
            (&https, 304, Some("/y"), complete, false, "final"),
            (&https, 305, Some("/y"), complete, false, "final"),
            // An https to http hop is not followed, and the 3xx is the final response.
            (
                &https,
                301,
                Some("http://api.example.test/y"),
                complete,
                false,
                "final",
            ),
            // A `Location` that resolves to a URL that cannot be sent is not followed.
            (
                &https,
                308,
                Some("ftp://api.example.test/y"),
                complete,
                false,
                "final",
            ),
            (
                &https,
                308,
                Some("https://user@api.example.test/y"),
                complete,
                false,
                "final",
            ),
            (
                &https,
                303,
                Some("/y"),
                HeaderDelivery::Unspecified,
                false,
                "failed",
            ),
            (
                &https,
                303,
                Some("/y"),
                HeaderDelivery::Incomplete,
                false,
                "failed",
            ),
            (&none, 302, Some("/y"), complete, false, "failed"),
            (&https, 0, None, HeaderDelivery::Unspecified, true, "failed"),
        ] {
            let outcome = outcome(sent, status, location, delivery, opaque).await;
            assert_eq!(
                name(&step(sent, &outcome, &mut false)),
                expected,
                "{status} {location:?} {delivery:?} {opaque}"
            );
        }
    }
}
