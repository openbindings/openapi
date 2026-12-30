//! What an author states about one address. Nothing is read from an operation's name.
use crate::{
    At, Loss, Representation,
    declared::{REASON, covers},
    exposed::can_fail,
    parameters::{Codec, Style, Written},
    shape::Shape,
    text::segment,
};
use serde_json::{Value, json};

/// Several values, one after the other, in one answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Stream {
    Lines,
    Events,
}
impl Stream {
    pub fn media(self) -> &'static str {
        match self {
            Self::Lines => "application/jsonl",
            Self::Events => "text/event-stream",
        }
    }
}

/// One way in which a success is written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Form {
    One(Representation),
    Each(Stream),
}
impl Form {
    pub fn media(self) -> &'static str {
        match self {
            Self::One(representation) => representation.media(),
            Self::Each(stream) => stream.media(),
        }
    }
}

/// What the content of a success holds of the operation's value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Carries {
    /// The value itself, whatever it is.
    Whole,
    /// Every member that does not stand in the header.
    Rest,
    /// This member alone. Only an existing binding states it.
    Member(String),
    /// Nothing, as every member stands in the header. Only an existing binding states it.
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Body {
    Nothing,
    /// Every member that no other place takes.
    Rest,
    Member(String),
    /// The input itself, whatever JSON it is.
    Whole,
}

/// One member at one name in the path, the query or the header.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub wire: String,
    pub member: String,
    pub codec: Codec,
}
impl Entry {
    pub fn new(wire: &str, member: &str, codec: Codec) -> Self {
        Self {
            wire: wire.to_owned(),
            member: member.to_owned(),
            codec,
        }
    }
}

/// Where one operation stands, and where each member of its input goes.
#[derive(Clone, Debug)]
pub struct Place {
    pub(crate) method: String,
    pub(crate) path: String,
    /// What follows the path in the key of the Paths Object: a query that never changes.
    pub(crate) tail: String,
    pub(crate) path_members: Vec<Entry>,
    pub(crate) query: Vec<Entry>,
    pub(crate) header: Vec<Entry>,
    pub(crate) cookie: Vec<Entry>,
    /// None for the rule of [`Place::at`].
    pub(crate) body: Option<Body>,
    pub(crate) except: Vec<(String, Vec<String>)>,
    pub(crate) request: Representation,
    pub(crate) response: Representation,
    pub(crate) stream: Option<Stream>,
    /// Further representations of a success, in the author's order.
    pub(crate) also: Vec<Representation>,
    /// The response headers that hold a member of the output, each with that member.
    pub(crate) response_headers: Vec<(String, String)>,
    pub(crate) carries: Carries,
    pub(crate) success: u16,
    pub(crate) empty: u16,
    pub(crate) outcomes: Vec<u16>,
    pub(crate) fails: Vec<(String, Value)>,
    pub(crate) accept: Vec<Loss>,
    /// What this package cannot do of it.
    pub(crate) wrong: Vec<String>,
    /// An existing binding states it, and its callers already send what it says.
    pub(crate) existing: bool,
    /// The members that such a binding places, where they are not the input's own.
    pub(crate) shape: Option<Shape>,
    /// None for what holds at the whole address.
    pub(crate) security: Option<Vec<Value>>,
}

impl Place {
    /// `POST /<operation>`, and the input is the JSON body, whatever JSON it is. It claims
    /// nothing about effects, and every input fits.
    pub fn usual(operation: &str) -> Self {
        let mut place = Self::at("POST", &format!("/{}", segment(operation)));
        place.body = Some(Body::Whole);
        place
    }
    /// A method and a path. `{name}` in the path takes the member of that name, and no other.
    /// A member that no other place takes goes into the query for GET, HEAD, DELETE, OPTIONS and
    /// TRACE, and into a JSON body otherwise. If no member has a place of its own, that body is
    /// the whole input. That the method fits what the operation does is the author's word:
    /// a caller may send GET, HEAD, PUT, DELETE, OPTIONS, TRACE and QUERY again.
    ///
    /// The method is one token, and HTTP tells its capital letters from small ones. OpenAPI 3.2
    /// has a field for QUERY, and lists every other method, such as `COPY`, as it is written
    /// here. OpenAPI 3.1 has neither, so [`crate::Exposures::describe_for`] refuses both there. An
    /// answer to HEAD has no content: the output is `false`, or each of its members has a
    /// [`Self::response_header`]. QUERY always has a body, and TRACE never has one.
    ///
    /// Fixed text can stand beside a field in one part, such as `/files/{id}.json`. A query
    /// after the path, such as `/files?view=all`, belongs to the address: every request has it.
    pub fn at(method: &str, path: &str) -> Self {
        let (path, tail) = path.split_at(path.find(['?', '#']).unwrap_or(path.len()));
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            tail: tail.to_owned(),
            path_members: vec![],
            query: vec![],
            header: vec![],
            cookie: vec![],
            body: None,
            except: vec![],
            request: Representation::Json,
            response: Representation::Json,
            stream: None,
            also: vec![],
            response_headers: vec![],
            carries: Carries::Whole,
            success: 200,
            empty: 204,
            outcomes: vec![],
            fails: vec![],
            accept: vec![],
            wrong: vec![],
            existing: false,
            shape: None,
            security: None,
        }
    }
    /// A member in the query under this name. A list is its name repeated for each item, and
    /// an object needs a style of its own ([`Self::query_as`]). A
    /// list that is optional and may be empty needs [`Loss::Blank`].
    pub fn query(mut self, name: &str, member: &str) -> Self {
        self.query
            .push(Entry::new(name, member, Codec::usual(At::Query)));
        self
    }
    /// A member in a header field.
    pub fn header(mut self, field: &str, member: &str) -> Self {
        self.header
            .push(Entry::new(field, member, Codec::usual(At::Header)));
        self
    }
    /// How the member of this name in the path is written. A list or an object there needs it.
    pub fn path_as(mut self, member: &str, style: Style) -> Self {
        self.path_members.push(Entry::new(member, member, style.0));
        self
    }
    /// A member in the query under this name, written in this style.
    pub fn query_as(mut self, name: &str, member: &str, style: Style) -> Self {
        self.query.push(Entry::new(name, member, style.0));
        self
    }
    /// A member in a header field, written in this style.
    pub fn header_as(mut self, field: &str, member: &str, style: Style) -> Self {
        self.header.push(Entry::new(field, member, style.0));
        self
    }
    /// A member in the cookie of this name. Its text is percent-encoded, as OpenAPI has it
    /// where no style is stated. The other cookies of a request are left alone.
    pub fn cookie(mut self, name: &str, member: &str) -> Self {
        self.cookie
            .push(Entry::new(name, member, Codec::usual(At::Cookie)));
        self
    }
    /// A member in the cookie of this name, written in this style.
    pub fn cookie_as(mut self, name: &str, member: &str, style: Style) -> Self {
        self.cookie.push(Entry::new(name, member, style.0));
        self
    }
    /// A member that is the whole query, without a name: JSON of any value, or one text.
    /// OpenAPI 3.2 has it, and 3.1 does not.
    pub fn querystring(mut self, member: &str, representation: Representation) -> Self {
        let written = match representation {
            Representation::Json => Written::Json,
            Representation::Text => Written::Text,
            Representation::Binary => {
                self.wrong.push(format!(
                    "{member} cannot be the whole query as binary. Take JSON or text"
                ));
                return self;
            }
        };
        self.query
            .push(Entry::new(member, member, Codec::whole(written)));
        self
    }
    /// One member is the whole JSON body. For GET, HEAD, DELETE and OPTIONS the author knows more
    /// than HTTP says, as [`Self::whole_body`] tells.
    pub fn body(mut self, member: &str) -> Self {
        self.body = Some(Body::Member(member.to_owned()));
        self
    }
    /// Every member without a place of its own stands in the JSON body, and the body is the
    /// whole input if no member has one. [`Self::at`] does so by itself where a body is usual.
    ///
    /// For GET, HEAD, DELETE and OPTIONS it is the author's word. OpenAPI allows a body there, and
    /// HTTP gives it no general meaning (RFC 9110 §9.3), so a server or a proxy on the way may
    /// refuse the request. The notes say so.
    pub fn whole_body(mut self) -> Self {
        self.body = Some(Body::Rest);
        self
    }
    /// Choose the request media for an entire input value. JSON unless specified.
    pub fn request_as(mut self, representation: Representation) -> Self {
        self.request = representation;
        self
    }
    /// Choose the media for one successful output value. JSON unless specified.
    pub fn respond_as(mut self, representation: Representation) -> Self {
        self.response = representation;
        self
    }
    /// A further representation of a successful output value. A caller asks for one with `Accept`,
    /// and [`crate::Exposed::choose`] finds it. The generated binding selects the one that is stated
    /// first, by [`Self::respond_as`], [`Self::lines`] or [`Self::events`].
    ///
    /// Beside several values this one holds exactly one value, which needs
    /// [`Loss::LateFailure`].
    pub fn also_respond_as(mut self, representation: Representation) -> Self {
        self.also.push(representation);
        self
    }
    /// A member of the output that stands in this header field of a success, and not in its
    /// content. The output is an object, and the member is a string. A text that no header field
    /// can hold, such as one with a line end, cannot be answered.
    pub fn response_header(mut self, field: &str, member: &str) -> Self {
        let entry = (field.to_owned(), member.to_owned());
        self.response_headers.push(entry);
        self
    }
    /// Texts that this member of the path never is here. The description says so, and a
    /// request with one is refused with 404. Two paths that some request fits both of need
    /// this on both sides: that request then reaches neither operation.
    pub fn except(mut self, member: &str, texts: &[&str]) -> Self {
        let texts = texts.iter().map(|text| text.to_string()).collect();
        self.except.push((member.to_owned(), texts));
        self
    }
    /// The operation can give several values: one JSON text on each line. No document says
    /// so, only its author.
    pub fn lines(mut self) -> Self {
        self.stream = Some(Stream::Lines);
        self
    }
    /// The operation can give several values: one server-sent event for each.
    pub fn events(mut self) -> Self {
        self.stream = Some(Stream::Events);
        self
    }
    /// The status of a success with a value or with several. 200 unless stated. An operation
    /// that states no output can give a value or none, so it uses this and [`Self::empty`]. One
    /// whose output is `false` uses only [`Self::empty`].
    pub fn success(mut self, status: u16) -> Self {
        self.success = status;
        self
    }
    /// The status of a success without a value. 204 unless stated.
    pub fn empty(mut self, status: u16) -> Self {
        self.empty = status;
        self
    }
    /// A value of the operation that is answered with a status from 400 on, such as a "not
    /// found" that its output declares. A caller receives it as a value, not as a failure.
    /// So nothing else at this address may be answered with this status, not even by a proxy.
    ///
    /// It can be 400, 402 to 406 or 408 to 599. Callers read 401 and 407 as a request to sign in.
    /// A status that this package refuses requests with at this address cannot be one either.
    pub fn outcome(mut self, status: u16) -> Self {
        self.outcomes.push(status);
        self
    }
    /// A failure that the host answers with here: a status such as `409`, a range such as
    /// `5XX`, or `default`, each stated once with its OpenAPI Response Object. [`crate::Exposed::failure`] then holds
    /// an answer to the media types and the required headers that are stated. For 400, 404,
    /// 406 and 415 it replaces what this package says of its own refusals, and
    /// [`crate::Exposed::refuse`] writes the stated form.
    pub fn fails(mut self, status: &str, response: Value) -> Self {
        self.fails.push((status.to_owned(), response));
        self
    }
    /// The logins that this operation takes, instead of those that
    /// [`crate::Exposures::logins`] states for all. Each is
    /// an OpenAPI Security Requirement Object, such as `{"login": ["orders:write"]}`, and a
    /// caller needs one of them. `{}` lets a caller in without any, and so does an empty list.
    /// It is described, and never checked.
    pub fn security(mut self, requirements: impl IntoIterator<Item = Value>) -> Self {
        self.security = Some(requirements.into_iter().collect());
        self
    }
    /// This operation takes calls without a login, whatever holds at the whole address.
    pub fn public(self) -> Self {
        self.security([])
    }
    /// Accepts a loss for this operation.
    pub fn accept(mut self, loss: Loss) -> Self {
        self.accept.push(loss);
        self
    }

    /// Every way in which a success is written, the preferred one first.
    pub(crate) fn forms(&self) -> impl Iterator<Item = Form> {
        let first = match self.stream {
            Some(stream) => Form::Each(stream),
            None => Form::One(self.response),
        };
        std::iter::once(first).chain(self.also.iter().copied().map(Form::One))
    }
    /// Whether a request's `Accept` decides how a success is written.
    pub(crate) fn negotiates(&self) -> bool {
        !self.also.is_empty()
    }
    /// The statuses that refuse a request before the host has its input, and what a new
    /// description says of each.
    pub(crate) fn refusals(&self, has_body: bool) -> Vec<(u16, Value)> {
        let text = |description: &str| match self.method == "HEAD" {
            true => json!({"description": description}),
            false => {
                json!({"description": description, "content": {(REASON): {"schema": {"type": "string"}}}})
            }
        };
        let mut all = vec![(
            400,
            text("The request does not say what this operation takes"),
        )];
        if !self.except.is_empty() {
            all.push((404, text("Nothing stands at this address")));
        }
        if self.negotiates() {
            let forms: Vec<_> = self.forms().map(Form::media).collect();
            let what = format!(
                "The Accept field of the request takes none of these: {}. Nothing was called",
                forms.join(", ")
            );
            all.push((406, text(&what)));
        }
        if has_body {
            let mut refusal = text("The body has an unsupported media type or content coding");
            refusal["headers"]["Accept-Encoding"] = json!({
                "description": "Only for a content coding refusal. Send the uncoded body without Content-Encoding.",
                "schema": {"type": "string", "enum": ["identity"]}
            });
            all.push((415, refusal));
        }
        all
    }
    /// Whether one of the stated failures covers this status. `default` stands beside the
    /// successes, and says nothing of them.
    pub(crate) fn declares(&self, status: u16) -> bool {
        can_fail(status)
            && self
                .fails
                .iter()
                .any(|(key, _)| covers(key, status).is_some())
    }
}
