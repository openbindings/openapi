//! How the host's result is written.
use crate::{
    At, Exposed, Refused, Representation, accept,
    declared::{PROBLEM, REASON, Reason, closest},
    exposed::can_fail,
    place::{Carries, Form, Stream},
    text::{object, unread},
};
use http::{HeaderName, HeaderValue, Method, Response, StatusCode, header, request::Parts};
use openbindings::{JsonRef, JsonValue};
use serde_json::json;
use std::fmt;

/// The description tells callers of no such answer, so none is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undeclared(pub(crate) String);
impl fmt::Display for Undeclared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Undeclared {}

/// An answer that this package writes, with a status that was checked with the place.
fn response<T>(status: u16, media: Option<&'static str>, body: T) -> Response<T> {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(status).expect("checked with the place");
    if let Some(media) = media {
        let media = HeaderValue::from_static(media);
        response.headers_mut().insert(header::CONTENT_TYPE, media);
    }
    response
}

/// A member's text as a header field. Callers read each octet as the character of that number.
fn field(value: JsonRef<'_>) -> Option<HeaderValue> {
    let text = value.as_str()?;
    if text.trim_matches([' ', '\t']) != text {
        return None;
    }
    let octets = text
        .chars()
        .map(u8::try_from)
        .collect::<Result<Vec<_>, _>>();
    HeaderValue::from_bytes(&octets.ok()?).ok()
}

/// How one request is answered: in the representation that its `Accept` prefers among those
/// of the address. [`Exposed::choose`] and [`crate::Mounted::choose`] give it.
#[derive(Clone, Copy, Debug)]
pub struct Reply<'a> {
    route: &'a Exposed,
    form: Form,
}
impl Reply<'_> {
    fn no<T>(&self, why: impl fmt::Display) -> Result<T, Undeclared> {
        Err(Undeclared(format!("{}: {why}", self.route.key)))
    }
    /// Says that another `Accept` could get another answer (RFC 9110 §12.5.5).
    fn varied<T>(&self, mut answer: Response<T>) -> Response<T> {
        if self.route.place.negotiates() {
            let accept = HeaderValue::from_static("Accept");
            answer.headers_mut().insert(header::VARY, accept);
        }
        answer
    }
    /// Whether this answer holds several values, one after the other. It is then written with
    /// [`Self::start`] and [`Self::item`], and otherwise with [`Self::answer`].
    pub fn several(&self) -> bool {
        matches!(self.form, Form::Each(_))
    }
    /// Success with one value, or without a value.
    ///
    /// Beside a representation for several values this one holds exactly one. Without a value,
    /// or where the operation gives a second one, answer with a failure that the description
    /// declares. It is an error for a result that callers could not read back as it was: one with
    /// half a surrogate pair in a text, or with an object that has one member name twice.
    pub fn answer(&self, value: Option<&JsonValue>) -> Result<Response<Vec<u8>>, Undeclared> {
        let (route, place) = (self.route, &self.route.place);
        let Form::One(representation) = self.form else {
            return self.no("it answers with several values");
        };
        let Some(value) = value else {
            if route.several() {
                return self.no("an answer in this representation needs exactly one value");
            }
            if route.full {
                return self.no("its description has no success without a value");
            }
            return Ok(self.varied(response(place.empty, None, vec![])));
        };
        if route.void {
            return self.no("its description has no success with a value");
        }
        if let Some(why) = unread(value.view()) {
            return self.no(format!("the result cannot be answered: {why}"));
        }
        let (content, fields) = match &place.carries {
            Carries::Whole => (Some(representation.write(value)?), vec![]),
            carries => match route.carry(carries, representation, value) {
                Ok(parts) => parts,
                Err(why) => return self.no(why),
            },
        };
        let media = content.is_some().then(|| representation.media());
        let mut answer = response(place.success, media, content.unwrap_or_default());
        answer.headers_mut().extend(fields);
        Ok(self.varied(answer))
    }
    /// The start of an answer with several values. An answer that fails after it has begun
    /// must not look whole: the host cuts the connection. One without values is this start
    /// and an ordinary end.
    pub fn start(&self) -> Result<Response<()>, Undeclared> {
        match self.form {
            Form::Each(stream) => {
                let start = response(self.route.place.success, Some(stream.media()), ());
                Ok(self.varied(start))
            }
            Form::One(_) => self.no("it answers with one value at most"),
        }
    }
    /// The bytes of one of several values. It is an error for the same values as [`Self::answer`].
    pub fn item(&self, value: &JsonValue) -> Result<Vec<u8>, Undeclared> {
        if let Some(why) = unread(value.view()) {
            return self.no(format!("one of the values cannot be answered: {why}"));
        }
        // A line end in JSON stands between tokens, never in a text.
        let line = value.text().replace(['\n', '\r'], " ");
        match self.form {
            Form::Each(Stream::Events) => Ok(format!("data: {line}\n\n").into_bytes()),
            Form::Each(Stream::Lines) => Ok(format!("{line}\n").into_bytes()),
            Form::One(_) => self.no("it answers with one value at most"),
        }
    }
}

/// The content, if there is any, and the header fields with members of the value.
type Parted = (Option<Vec<u8>>, Vec<(HeaderName, HeaderValue)>);

/// Answering. Each answer is one that the description declares, or none.
impl Exposed {
    /// The representation in which this request is answered, for an address that has several.
    /// Ask before anything is called: where the request's `Accept` takes none of them, this is a
    /// refusal with 406, and [`Self::refuse`] answers it.
    ///
    /// The closest range decides for each representation, and the highest weight wins
    /// (RFC 9110 §12.5.1). Among equals it is the one that the author stated first, and so it is
    /// without an `Accept`. An address with one representation has nothing to choose, so
    /// `Accept` is disregarded there. RFC 9110 §12.5.1 lets a server do that, and answer as if
    /// the response were not negotiated.
    pub fn choose(&self, request: &Parts) -> Result<Reply<'_>, Refused> {
        let reply = |form| Reply { route: self, form };
        let first = self.place.forms().next().expect("one at least");
        if !self.place.negotiates() {
            return Ok(reply(first));
        }
        let ranges = accept::ranges(&request.headers);
        if ranges.is_empty() {
            return Ok(reply(first));
        }
        let mut best = (0, None);
        for form in self.place.forms() {
            let weight = accept::weight(&ranges, form.media());
            if weight > best.0 {
                best = (weight, Some(form));
            }
        }
        best.1.map(reply).ok_or_else(|| {
            let all: Vec<_> = self.place.forms().map(Form::media).collect();
            Refused {
                at: At::Header,
                status: StatusCode::NOT_ACCEPTABLE,
                message: format!(
                    "the Accept field takes none of the representations here: {}",
                    all.join(", ")
                ),
            }
        })
    }
    /// The one representation of this address.
    fn only(&self) -> Result<Reply<'_>, Undeclared> {
        match self.place.negotiates() {
            true => Err(Undeclared(format!(
                "{}: it has several representations. Answer with what `choose` gives for the request",
                self.key
            ))),
            false => Ok(Reply {
                route: self,
                form: self.place.forms().next().expect("one at least"),
            }),
        }
    }
    /// Success with one value, or without a value. It is an error at an address with several
    /// representations, where [`Self::choose`] gives the one for a request.
    pub fn answer(&self, value: Option<&JsonValue>) -> Result<Response<Vec<u8>>, Undeclared> {
        self.only()?.answer(value)
    }
    /// The start of an answer with several values, as [`Reply::start`] gives it. It is an error
    /// at an address with several representations, where [`Self::choose`] gives the one for a
    /// request.
    pub fn start(&self) -> Result<Response<()>, Undeclared> {
        self.only()?.start()
    }
    /// The bytes of one of several values, as [`Reply::item`] gives them.
    pub fn item(&self, value: &JsonValue) -> Result<Vec<u8>, Undeclared> {
        self.only()?.item(value)
    }

    /// Takes a value apart whose members stand in the header and in the content.
    fn carry(
        &self,
        carries: &Carries,
        representation: Representation,
        value: &JsonValue,
    ) -> Result<Parted, String> {
        let members = value.view().members();
        let members = members.ok_or("the result needs to be an object")?;
        let mut fields = Vec::<(HeaderName, HeaderValue)>::new();
        let (mut rest, mut content) = (vec![], None);
        for one in members {
            let name = one.name.as_str().ok_or("a member's name is no text")?;
            let told = self.told.iter().find(|it| it.member == name);
            let body = matches!(carries, Carries::Member(it) if *it == name);
            if let Some(told) = told {
                let held = field(one.value).ok_or_else(|| {
                    format!("{name} in the result is nothing that a header field can hold")
                })?;
                fields.push((told.field.clone(), held));
            } else if body {
                let held = representation.write(&one.value.to_owned());
                content = Some(held.map_err(|why| format!("{name}: {why}"))?);
            } else {
                rest.push((name.into_owned(), one.value.text().into_owned()));
            }
        }
        let there = |field: &HeaderName| fields.iter().any(|(it, _)| it == field);
        let mut told = self.told.iter();
        if let Some(missing) = told.find(|it| it.required && !there(&it.field)) {
            return Err(format!(
                "the result has no {}, which stands in the header",
                missing.member
            ));
        }
        if *carries == Carries::Rest {
            return Ok((Some(object(&rest).into_bytes()), fields));
        }
        // Left out, a member would be missing in what the caller receives.
        if let Some((name, _)) = rest.first() {
            return Err(format!(
                "the result has {name}, which no part of the answer holds"
            ));
        }
        match carries {
            Carries::Member(name) if content.is_none() => {
                Err(format!("the result has no {name}, which is the content"))
            }
            _ => Ok((content, fields)),
        }
    }

    /// A value that comes with a status stated as [`crate::Place::outcome`]. It is JSON,
    /// whatever representations a success has.
    pub fn outcome(
        &self,
        status: StatusCode,
        value: &JsonValue,
    ) -> Result<Response<Vec<u8>>, Undeclared> {
        let no = |why: String| Err(Undeclared(format!("{}: {why}", self.key)));
        if !self.place.outcomes.contains(&status.as_u16()) {
            return no(format!("no value is described for {status}"));
        }
        if let Some(why) = unread(value.view()) {
            return no(format!("the value for {status} cannot be answered: {why}"));
        }
        let media = Representation::Json.media();
        let body = value.bytes().into_owned();
        Ok(response(status.as_u16(), Some(media), body))
    }
    /// Whether the description tells callers of this failure, also where it is one of this
    /// package's own refusals. A status that comes with a value is none, whatever range is
    /// stated beside it, and neither is a success under `default`. [`Self::failure`] answers
    /// with these and no others.
    pub fn declares(&self, status: StatusCode) -> bool {
        let status = status.as_u16();
        let comes = can_fail(status) && !self.place.outcomes.contains(&status);
        comes && closest(&self.declared, status).is_some()
    }
    /// A failure before the first value, as the host words it. It comes back unchanged if it is
    /// one that the description declares: by its status, its `Content-Type`, whether it has
    /// content, and each header field that is required. A 3xx with a `Location` is no failure:
    /// callers can follow it (RFC 9110 §15.4), and take what they find there for a value.
    ///
    /// What the content says is **not** held against the declared schema. The host answers for
    /// that. Nothing is compared either where [`crate::Place::fails`] states a reference to
    /// another document. A status that this package refuses requests with is described as plain
    /// text, also beside a stated range, unless `fails` states that very status.
    pub fn failure(&self, answer: Response<Vec<u8>>) -> Result<Response<Vec<u8>>, Undeclared> {
        let status = answer.status();
        let no = |why: &str| Err(Undeclared(format!("{}: {status}: {why}", self.key)));
        if !self.declares(status) {
            return no("the description does not declare it");
        }
        if status == StatusCode::NOT_MODIFIED && !answer.body().is_empty() {
            return no("an answer with this status has no content");
        }
        if self.method == Method::HEAD && !answer.body().is_empty() {
            return no("an answer to HEAD has no content");
        }
        let declared = closest(&self.declared, status.as_u16());
        match declared.and_then(|it| it.refuses(&answer)) {
            Some(why) => no(&why),
            None => Ok(answer),
        }
    }
    /// The answer to a request that [`Self::decode`] or [`Self::choose`] refused, with the reason
    /// as plain text. An answer to HEAD has no content, so it has the status alone.
    ///
    /// Where [`crate::Place::fails`] states the status, the answer has the stated form: the
    /// reason as text, no content, or problem details (RFC 9457) with `title`, `status` and
    /// `detail`. It is an error if none of these is certainly what is stated.
    /// [`crate::Exposures::notes`] names each such status before anything is offered, and
    /// [`Self::failure`] then answers in the host's own words.
    pub fn refuse(&self, why: &Refused) -> Result<Response<Vec<u8>>, Undeclared> {
        let status = why.status.as_u16();
        let text = || response(status, Some(REASON), why.message.clone().into_bytes());
        let mut answer = match self.reasons.get(&status) {
            Some(Ok(Reason::Nothing)) => response(status, None, vec![]),
            None | Some(Ok(_)) if self.method == Method::HEAD => response(status, None, vec![]),
            None | Some(Ok(Reason::Text)) => text(),
            Some(Ok(Reason::Problem)) => {
                let title = why.status.canonical_reason().unwrap_or_default();
                let problem = json!({"title": title, "status": status, "detail": why.message});
                response(status, Some(PROBLEM), problem.to_string().into_bytes())
            }
            Some(Err(other)) => {
                return Err(Undeclared(format!(
                    "{}: the reason cannot be written with {}: {other}. Answer with `failure`",
                    self.key, why.status
                )));
            }
        };
        let headers = answer.headers_mut();
        if why.status == StatusCode::NOT_ACCEPTABLE {
            headers.insert(header::VARY, HeaderValue::from_static("Accept"));
        }
        // RFC 9110 §12.5.3 reserves this hint on 415 for coding refusals.
        if why.status == StatusCode::UNSUPPORTED_MEDIA_TYPE && why.at == At::Header {
            headers.insert(
                header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
        }
        Ok(answer)
    }
}
