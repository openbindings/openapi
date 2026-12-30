//! What a request at an address means.
use crate::{
    Exposed, Representation, logins, parameters,
    place::Body,
    text::{object, uncounted, unsound},
};
use dynamic_openapi_client::inspect::MediaType;
use http::{StatusCode, header, request::Parts};
use openbindings::{JsonLimits, JsonValue};
use std::fmt;

/// A part of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum At {
    /// The path.
    Path,
    /// The query.
    Query,
    /// A header field other than the body's media type. A 415 here rejects Content-Encoding.
    Header,
    /// A cookie.
    Cookie,
    /// The body's media type.
    Media,
    /// The body.
    Body,
}
impl At {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Header => "header",
            Self::Cookie => "cookie",
            Self::Media => "content type",
            Self::Body => "body",
        }
    }
}

/// Why a request is no input. It names a place, and never what was sent there.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Refused {
    /// The part that is wrong.
    pub at: At,
    /// 400, 404, 406 or 415, which a new description declares. An existing source need not, and
    /// [`crate::Mounts::notes`] says where. [`crate::Mounted::decode`] also gives 405 for a
    /// request with another method than the one it was found by.
    pub status: StatusCode,
    /// The reason, fit for the caller.
    pub message: String,
}
impl Refused {
    pub(crate) fn new(at: At, message: impl Into<String>) -> Self {
        let status = if at == At::Media {
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        } else {
            StatusCode::BAD_REQUEST
        };
        Self {
            at,
            status,
            message: message.into(),
        }
    }
}
impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Refused {}

/// Reading.
impl Exposed {
    /// The API keys that this request has in its query: the name of each security scheme, with
    /// the text that was sent for it. Nothing has checked them, and [`Self::decode`] leaves them
    /// out of the input.
    ///
    /// A key that is there twice is given twice, and one that is no percent-encoded UTF-8 is left
    /// out. `decode` refuses both requests. So a host that looks here first takes a key only if it
    /// is given once, and calls nothing before `decode` has read the request.
    pub fn query_keys(&self, request: &Parts) -> Vec<(&str, String)> {
        parameters::logins(&self.keys, request)
    }
    /// The operation's input, and `None` for a call without input. `path` is what follows
    /// the mount point, as it was sent. The input is neither checked against the
    /// operation's schema nor authorized, and nothing is called.
    ///
    /// `limits` hold for the body as it was sent, and in the same way for each value outside it.
    /// The input itself can be a level or two deeper and some bytes longer, by the members that
    /// hold these.
    pub fn decode(
        &self,
        request: &Parts,
        path: &str,
        body: &[u8],
        limits: JsonLimits,
    ) -> Result<Option<JsonValue>, Refused> {
        let held = self.holds(path).ok_or_else(|| {
            let mut why = Refused::new(At::Path, "nothing stands at this address");
            // Where 404 comes with a value, a caller would read this as one.
            if !self.place.outcomes.contains(&404) {
                why.status = StatusCode::NOT_FOUND;
            }
            why
        })?;
        logins::once(&self.other_keys, request)?;
        let mut members =
            parameters::read(&self.slots, &self.fixed, &self.keys, &held, request, limits)?;
        // This decoder receives the representation as sent and implements
        // no content codings. Never reinterpret coded bytes as plain JSON
        // or treat a truncated coded value as an absent optional input.
        if request.headers.contains_key(header::CONTENT_ENCODING) {
            let message = "this route does not accept Content-Encoding";
            if self.body == Body::Nothing {
                return Err(Refused::new(At::Body, message));
            }
            return Err(Refused {
                at: At::Header,
                status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
                message: message.into(),
            });
        }
        let representation = self.place.request;
        let unmarked = !request.headers.contains_key(header::CONTENT_TYPE);
        if body.is_empty() && (representation == Representation::Json || unmarked) {
            if self.body_required {
                return Err(Refused::new(At::Body, "the body is missing"));
            }
            let given = self.nothing_is_empty || !members.is_empty();
            return given.then(|| input(&members)).transpose();
        }
        if self.body == Body::Nothing {
            return Err(Refused::new(At::Body, "this address takes no body"));
        }
        if !marked_as(request, representation) {
            return Err(Refused::new(
                At::Media,
                format!(
                    "the body needs one Content-Type field with {}",
                    representation.media()
                ),
            ));
        }
        let no = |why: &str| Refused::new(At::Body, why);
        let body = representation.read(body, limits).map_err(|why| no(&why))?;
        if let Some(why) = unsound(&body) {
            return Err(no(&format!("the body {why}")));
        }
        match &self.body {
            Body::Member(member) => members.push((member.clone(), body.text().into_owned())),
            Body::Rest if !self.slots.is_empty() => {
                for member in body
                    .view()
                    .members()
                    .ok_or_else(|| no("the body is no object"))?
                {
                    let name = member
                        .name
                        .as_str()
                        .ok_or_else(|| no("a member's name is no text"))?;
                    if self.slots.iter().any(|slot| slot.member == name) {
                        return Err(no(&format!(
                            "{name} has its own place, and it is not the body"
                        )));
                    }
                    members.push((name.into_owned(), member.value.text().into_owned()));
                }
            }
            _ => return Ok(Some(body)),
        }
        input(&members).map(Some)
    }
}

/// The members as one value. Each has been read within the host's limits, which hold for what
/// was sent. The levels, names and bytes that stand around them here are not the caller's.
pub(crate) fn input(members: &[(String, String)]) -> Result<JsonValue, Refused> {
    let mut limits = uncounted(JsonLimits::default());
    (limits.max_depth, limits.max_nodes) = (usize::MAX, usize::MAX);
    JsonValue::parse_with_limits(object(members), limits)
        .map_err(|_| Refused::new(At::Body, "the request holds more than an input can"))
}

// Another type using JSON syntax (for example, a merge patch) is not a match.
fn marked_as(request: &Parts, representation: Representation) -> bool {
    let mut fields = request.headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(field), None) = (fields.next(), fields.next()) else {
        return false;
    };
    field
        .to_str()
        .ok()
        .and_then(|text| MediaType::parse(text.trim_matches([' ', '\t'])))
        .is_some_and(|media| representation.accepts(&media))
}
