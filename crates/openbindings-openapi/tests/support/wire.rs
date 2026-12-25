//! A recording host that defaults to an empty 204, and a call helper
//! that drives one binding invocation to its terminal outcome. Needs the `sdk` support
//! module beside it at the crate root.
#![allow(dead_code)]
use crate::sdk;
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings_invocation::{BindingInvoker, InvocationError};
use serde_json_compat::{Value, json};
use std::{cell::RefCell, pin::Pin, rc::Rc, sync::Arc};

#[allow(unused_imports)]
pub use sdk::{challenge, value};

/// What reached the wire for one request.
#[derive(Clone, Debug, PartialEq)]
pub struct Wire {
    pub method: String,
    pub target: String,
    /// Lowercased names with their values, in order.
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}
impl Wire {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut values = self.headers.iter().filter(|(n, _)| n == name);
        let value = values.next().map(|(_, v)| v.as_str());
        assert!(values.next().is_none(), "one {name} header at most");
        value
    }
}
pub type Seen = Rc<RefCell<Vec<Wire>>>;

/// A host for calls that must be refused before anything is sent: it fails when it is called.
pub fn no_host() -> impl Fn(PreparedRequest, Cancellation) -> std::future::Ready<Outcome> {
    |_, _| panic!("a call that must be refused was sent")
}
pub fn host(
    seen: Seen,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    host_status(seen, 204)
}
pub fn host_status(
    seen: Seen,
    status: u16,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    host_reply(seen, status, None, &[])
}
/// A recording host answering `status` with `body` under `media`.
pub fn host_reply(
    seen: Seen,
    status: u16,
    media: Option<&'static str>,
    body: &'static [u8],
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    let headers = media.map(|media| ("content-type", media));
    host_replies(seen, vec![(status, headers.into_iter().collect(), body)])
}
/// One response: its status, headers and body.
pub type Reply = (u16, Vec<(&'static str, &'static str)>, &'static [u8]);
/// A recording host giving each request the next of `replies`, the last one again after it.
pub fn host_replies(
    seen: Seen,
    replies: Vec<Reply>,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let at = seen.borrow().len().min(replies.len() - 1);
        let (status, headers, body) = replies[at].clone();
        let seen = seen.clone();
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
                            body: wire.body().map(|b| String::from_utf8(b.to_vec()).unwrap()),
                        });
                        let mut response = ResponseInput::new(
                            status,
                            (headers.iter())
                                .map(|(name, value)| Header::new(*name, *value))
                                .collect(),
                            Arc::from(body),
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

/// A source of `kind` embedding `document`, at `location` when one is given.
pub struct Source {
    pub kind: String,
    /// The source data's JSON text.
    pub data: String,
}
pub fn source(kind: &str, document: &Value, location: Option<&str>) -> Source {
    Source {
        kind: kind.into(),
        data: sdk::source_data(document, location),
    }
}

/// Invoke one binding with the given input values, then close input. Every response
/// here is an empty 204, so a successful call emits no value.
pub async fn call<P: BindingInvoker>(
    provider: &P,
    source: &Source,
    path: &str,
    method: &str,
    inputs: &[&str],
    context: Option<&Value>,
) -> Result<(), InvocationError> {
    let binding = json!({"path": path, "method": method});
    call_bound(provider, source, &binding, inputs, context).await
}
/// [`call`] with the whole binding data given.
pub async fn call_bound<P: BindingInvoker>(
    provider: &P,
    source: &Source,
    binding: &Value,
    inputs: &[&str],
    context: Option<&Value>,
) -> Result<(), InvocationError> {
    let request = sdk::request(&source.kind, &source.data, binding, context);
    let values = sdk::values(provider, request, inputs).await?;
    assert!(values.is_empty(), "an empty response emits no value");
    Ok(())
}
