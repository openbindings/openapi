//! What a request at an address means, and how the host's result is written.
use crate::{
    Exposed, Representation,
    exposed::{Slot, refusals},
    place::{Body, Stream},
    text::{decoded, object},
};
use dynamic_openapi_client::inspect::MediaType;
use http::{HeaderValue, Response, StatusCode, header, request::Parts};
use openbindings::{JsonLimits, JsonValue};
use std::fmt;

/// A part of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// The path.
    Path,
    /// The query.
    Query,
    /// A header field other than the body's media type. A 415 here rejects Content-Encoding.
    Header,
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
            Self::Media => "content type",
            Self::Body => "body",
        }
    }
}

/// Why a request is no input. It names a place, and never what was sent there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    /// The part that is wrong.
    pub at: At,
    /// 400, 404 or 415, which the description declares.
    pub status: StatusCode,
    /// The reason, fit for the caller.
    pub message: String,
}
impl Refused {
    fn new(at: At, message: impl Into<String>) -> Self {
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

/// The description tells callers of no such answer, so none is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undeclared(pub(crate) String);
impl fmt::Display for Undeclared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Undeclared {}

type Members = Vec<(String, String)>;

/// Reading.
impl Exposed {
    /// The operation's input, and `None` for a call without input. `path` is what follows
    /// the mount point, as it was sent. The input is neither checked against the
    /// operation's schema nor authorized, and nothing is called.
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
        let mut held = held.into_iter();
        let query = self.query(request)?;
        let mut members = Members::new();
        for slot in &self.slots {
            let no = |why: &str| {
                Refused::new(
                    slot.at,
                    format!("{} in the {} {why}", slot.wire, slot.at.name()),
                )
            };
            let texts: Vec<_> = match slot.at {
                At::Path => {
                    let raw = held.next().expect("as many as the path has fields");
                    vec![decoded(raw).ok_or_else(|| no("is no percent-encoded UTF-8"))?]
                }
                At::Query => query
                    .iter()
                    .filter(|(name, _)| *name == slot.wire)
                    .map(|(_, text)| text.clone())
                    .collect(),
                _ => {
                    let text = |value: &HeaderValue| value.to_str().map(str::to_owned);
                    let all = request
                        .headers
                        .get_all(&*slot.wire)
                        .iter()
                        .map(text)
                        .collect::<Result<_, _>>();
                    all.map_err(|_| no("is not plain text"))?
                }
            };
            members.extend(
                slot.read(&texts)
                    .map_err(no)?
                    .map(|value| (slot.member.clone(), value)),
            );
        }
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
            return Ok(given.then(|| JsonValue::parse(object(&members)).expect("made from JSON")));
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
        if body.has_duplicate_names() {
            return Err(no("a member of the body is there twice"));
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
        Ok(Some(
            JsonValue::parse(object(&members)).expect("made from JSON"),
        ))
    }

    fn query(&self, request: &Parts) -> Result<Members, Refused> {
        let mut found = Members::new();
        for pair in request
            .uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|pair| !pair.is_empty())
        {
            let has_equals = pair.contains('=');
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let text = |raw: &str| decoded(&raw.replace('+', " "));
            let pair = text(name)
                .zip(text(value))
                .ok_or_else(|| Refused::new(At::Query, "the query is no percent-encoded UTF-8"))?;
            let Some(slot) = self
                .slots
                .iter()
                .find(|slot| slot.at == At::Query && slot.wire == pair.0)
            else {
                return Err(Refused::new(
                    At::Query,
                    "the query names a parameter that is not there",
                ));
            };
            if slot.pipe_delimited && (!has_equals || value.contains(['|', '+'])) {
                return Err(Refused::new(
                    At::Query,
                    "a pipe-delimited array needs one name=value pair with percent-encoded separators and data",
                ));
            }
            found.push(pair);
        }
        Ok(found)
    }
}

impl Slot {
    /// The JSON text of a member, from every text that the request has for it.
    fn read(&self, texts: &[String]) -> Result<Option<String>, &'static str> {
        let mut values = Vec::new();
        let read = |text: &str| self.scalar.read(text).ok_or("is not of its type");
        if self.pipe_delimited && !texts.is_empty() {
            let [text] = texts else {
                return Err("is there twice");
            };
            // OA31-064 and OA31-067 reserve %7C for the delimiter. After
            // decoding once, %257C is still the three literal characters %7C.
            for item in text.split('|') {
                values.push(read(item)?);
            }
        } else {
            for text in texts {
                values.push(read(text)?);
            }
        }
        match &*values {
            [] if self.required => Err("is missing"),
            [] => Ok(None),
            _ if self.list => Ok(Some(format!("[{}]", values.join(",")))),
            [_] => Ok(values.pop()),
            _ => Err("is there twice"),
        }
    }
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

fn response(status: u16, media: &str, body: Vec<u8>) -> Result<Response<Vec<u8>>, Undeclared> {
    let status = StatusCode::from_u16(status).expect("checked with the place");
    let media = HeaderValue::from_str(media)
        .map_err(|_| Undeclared("the media type is no header value".into()))?;
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, media);
    Ok(response)
}

/// Answering. Each answer is one that the description declares, or none.
impl Exposed {
    /// Success with one value, or without a value.
    pub fn answer(&self, value: Option<&JsonValue>) -> Result<Response<Vec<u8>>, Undeclared> {
        let no = |why: &str| Err(Undeclared(format!("{}: {why}", self.key)));
        match value {
            _ if self.several() => no("it answers with several values"),
            Some(_) if self.void => no("its description says that it never gives a value"),
            Some(value) => response(
                self.place.success,
                self.place.response.media(),
                self.place.response.write(value)?,
            ),
            None => {
                let mut empty = Response::new(vec![]);
                *empty.status_mut() =
                    StatusCode::from_u16(self.place.empty).expect("checked with the place");
                Ok(empty)
            }
        }
    }
    /// The start of an answer with several values. An answer that fails after it has begun
    /// must not look whole: the host cuts the connection.
    pub fn start(&self) -> Result<Response<()>, Undeclared> {
        match self.place.stream {
            Some(stream) => Ok(response(self.place.success, stream.media(), vec![])?.map(|_| ())),
            None => Err(Undeclared(format!(
                "{}: it answers with one value at most",
                self.key
            ))),
        }
    }
    /// The bytes of one of several values.
    pub fn item(&self, value: &JsonValue) -> Vec<u8> {
        // A line end in JSON stands between tokens, never in a text.
        let line = value.text().replace(['\n', '\r'], " ");
        match self.place.stream {
            Some(Stream::Events) => format!("data: {line}\n\n"),
            _ => format!("{line}\n"),
        }
        .into_bytes()
    }
    /// A value that comes with a status stated as [`crate::Place::outcome`].
    pub fn outcome(
        &self,
        status: StatusCode,
        value: &JsonValue,
    ) -> Result<Response<Vec<u8>>, Undeclared> {
        match self.place.outcomes.contains(&status.as_u16()) {
            true => response(
                status.as_u16(),
                "application/json",
                value.bytes().into_owned(),
            ),
            false => Err(Undeclared(format!(
                "{}: no value is described for {status}",
                self.key
            ))),
        }
    }
    /// Whether the description tells callers of this failure. A status that comes with a
    /// value is none, whatever range is stated beside it.
    pub fn declares(&self, status: StatusCode) -> bool {
        let own = || {
            refusals(self.body != Body::Nothing, !self.place.except.is_empty())
                .any(|(own, _)| own == status.as_u16())
        };
        !self.place.outcomes.contains(&status.as_u16())
            && (self.place.declares(status.as_u16()) || own())
    }
    /// A failure before the first value, in the host's own words. `media` and `body` are not
    /// compared with the Response Object that [`crate::Place::fails`] states for the status.
    pub fn failure(
        &self,
        status: StatusCode,
        media: &str,
        body: Vec<u8>,
    ) -> Result<Response<Vec<u8>>, Undeclared> {
        match (status.is_client_error() || status.is_server_error()) && self.declares(status) {
            true => response(status.as_u16(), media, body),
            false => Err(Undeclared(format!(
                "{}: the description does not declare {status}",
                self.key
            ))),
        }
    }
    /// The answer to a request that [`Self::decode`] refused: the reason as plain text. A
    /// host that words it otherwise says so with [`crate::Place::fails`].
    pub fn refuse(&self, why: &Refused) -> Response<Vec<u8>> {
        let mut answer = response(
            why.status.as_u16(),
            REASON,
            why.message.clone().into_bytes(),
        )
        .expect("a media type");
        // RFC 9110 §12.5.3 reserves this hint on 415 for coding refusals.
        if why.status == StatusCode::UNSUPPORTED_MEDIA_TYPE && why.at == At::Header {
            answer.headers_mut().insert(
                header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
        }
        answer
    }
}
pub(crate) const REASON: &str = "text/plain; charset=utf-8";
