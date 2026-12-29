//! What an author states about one address. Nothing is read from an operation's name.
use crate::{Loss, Representation, text::segment};
use serde_json::Value;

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

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Body {
    Nothing,
    /// Every member that no other place takes.
    Rest,
    Member(String),
    /// The input itself, whatever JSON it is.
    Whole,
}

/// Where one operation stands, and where each member of its input goes.
#[derive(Clone, Debug)]
pub struct Place {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) path_members: Vec<(String, String)>,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) header: Vec<(String, String)>,
    /// None for the rule of [`Place::at`].
    pub(crate) body: Option<Body>,
    pub(crate) except: Vec<(String, Vec<String>)>,
    pub(crate) request: Representation,
    pub(crate) response: Representation,
    pub(crate) stream: Option<Stream>,
    pub(crate) success: u16,
    pub(crate) empty: u16,
    pub(crate) outcomes: Vec<u16>,
    pub(crate) fails: Vec<(String, Value)>,
    pub(crate) accept: Vec<Loss>,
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
    /// A member that no other place takes goes into the query for GET and DELETE, and into a
    /// JSON body otherwise. If no member has a place of its own, that body is the whole input. That the method fits what the operation does is the author's word:
    /// a caller may send GET, PUT and DELETE again.
    pub fn at(method: &str, path: &str) -> Self {
        Self {
            method: method.to_owned(),
            path: path.to_owned(),
            path_members: vec![],
            query: vec![],
            header: vec![],
            body: None,
            except: vec![],
            request: Representation::Json,
            response: Representation::Json,
            stream: None,
            success: 200,
            empty: 204,
            outcomes: vec![],
            fails: vec![],
            accept: vec![],
        }
    }
    /// A member in the query under this name. A list is its name repeated for each item. A
    /// list that is optional and may be empty needs [`Loss::Blank`].
    pub fn query(mut self, name: &str, member: &str) -> Self {
        self.query.push((name.to_owned(), member.to_owned()));
        self
    }
    /// A member in a header field.
    pub fn header(mut self, field: &str, member: &str) -> Self {
        self.header.push((field.to_owned(), member.to_owned()));
        self
    }
    /// One member is the whole JSON body.
    pub fn body(mut self, member: &str) -> Self {
        self.body = Some(Body::Member(member.to_owned()));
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
    pub fn outcome(mut self, status: u16) -> Self {
        self.outcomes.push(status);
        self
    }
    /// A failure that the host answers with here: a status such as `409`, a range such as
    /// `5XX`, or `default`, with its OpenAPI Response Object. For 400, 404 and 415 it
    /// replaces what this package says of its own refusals.
    pub fn fails(mut self, status: &str, response: Value) -> Self {
        self.fails.push((status.to_owned(), response));
        self
    }
    /// Accepts a loss for this operation.
    pub fn accept(mut self, loss: Loss) -> Self {
        self.accept.push(loss);
        self
    }
}
