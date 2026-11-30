//! Following redirects. The client's step derives the request that follows a redirect,
//! applying the method, content, credential and downgrade rules and the chain limit
//! (`Limits::redirects`, 20 by default and never more than [`MAX`]). The adapter sends that
//! request through the same `Transport::execute` as a separate call, and this module maps
//! the step's answer onto the kinds' outcomes.
//!
//! The kinds decide whether a redirect is followed before its ceiling applies (OA31-113):
//! a `Location` that is not a URI reference, or that resolves to a URL that cannot be sent
//! (OA31-093: the URL Standard's parser rejects it, its scheme is not `http` or `https`, it
//! holds userinfo, or its serialization is not an RFC 3986 URI), and a redirect from
//! `https` to `http`, leave the 3xx as the final response. This module classifies those with
//! the kinds' URL rules before asking the client's step, so neither a ceiling nor the
//! client's own reading of a URL changes the outcome.
use dynamic_openapi_client::{
    Outcome,
    diagnostics::{Code, DiagnosticReason, RedirectRefusal},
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
    /// The invocation completes unsuccessfully with no value.
    Failed,
}

/// The request that follows `outcome`, which `sent` produced, or how the chain ends.
pub(crate) fn step(sent: &PreparedRequest, outcome: &Outcome) -> Result<PreparedRequest, End> {
    // Only a hop the host received completely can lead to another. A reported transport
    // failure or a truncated body makes the invocation unsuccessful before a next request
    // is derived, whatever the headers say; a final response is refused alike when read.
    if outcome.error().is_some()
        || outcome.dispatch() != DispatchEvidence::Dispatched
        || outcome.body_state() != Some(BodyState::Complete)
    {
        return Err(End::Failed);
    }
    if unfollowable(sent, outcome) {
        return Err(End::Final);
    }
    let refusal = match sent.follow_redirect(outcome) {
        Ok(Some(next)) => return Ok(next),
        // No response, a status that is not a redirect to follow (300, 304 and 305
        // included), or no `Location`.
        Ok(None) => return Err(End::Final),
        Err(refusal) => refusal,
    };
    // A browser's manual redirect is opaque: it exposes neither a `Location` to follow
    // nor a status to read as the final response. Letting the platform follow it would
    // skip the credential and downgrade rules, so a host that cannot observe a redirect
    // makes the call unsuccessful.
    if refusal.code() == Code::OpaqueRedirect {
        return Err(End::Failed);
    }
    Err(match refusal.reason() {
        // An https to http hop is not followed, nor a `Location` that is not a URI
        // reference or resolves to a URL that cannot be sent: the 3xx is the final response.
        Some(DiagnosticReason::Redirect(
            RedirectRefusal::Downgrade | RedirectRefusal::Location,
        )) => End::Final,
        // More redirects than the limit, incomplete header evidence, or evidence the
        // client cannot admit.
        _ => End::Failed,
    })
}

/// Whether `outcome` is a redirect the kinds do not follow, its 3xx the final response: one
/// `Location` field that is not a URI reference or resolves to a URL that cannot be sent,
/// several `Location` field lines, or a redirect from `https` to `http`. A status that is not
/// a redirect, header evidence that is not complete, and no `Location` are the client
/// step's to answer.
fn unfollowable(sent: &PreparedRequest, outcome: &Outcome) -> bool {
    let (Some(status), Some(headers)) = (outcome.status(), outcome.headers()) else {
        return false;
    };
    if !matches!(status, 301 | 302 | 303 | 307 | 308)
        || outcome.header_delivery() != Some(HeaderDelivery::Complete)
        || outcome.omitted_header_lines() != Some(0)
    {
        return false;
    }
    let mut locations = headers
        .iter()
        .filter(|h| h.name().eq_ignore_ascii_case("location"));
    let Some(location) = locations.next() else {
        return false;
    };
    if locations.next().is_some() {
        return true;
    }
    let Some(next) = std::str::from_utf8(location.value())
        .ok()
        .and_then(|reference| next_target(reference, sent.target()))
    else {
        return true;
    };
    sent.target().starts_with("https:") && next.scheme() == "http"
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
            Err(End::Final) => "final",
            Err(End::Failed) => "failed",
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
                name(&step(sent, &outcome)),
                expected,
                "{status} {location:?} {delivery:?} {opaque}"
            );
        }
    }
}
