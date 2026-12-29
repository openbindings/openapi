//! Places checked against the operations of a document.
use crate::{
    Limit, Loss, Place, Representation, Target, Unfit,
    place::Body,
    request::At,
    shape::{Member, Shape},
    targets::{Side, dispute},
    text::{Scalar, decoded, fields, fits, fixed, one_path},
};
use http::Method;
use openbindings::ConformantDocument;

#[derive(Clone, Debug)]
pub(crate) struct Slot {
    pub at: At,
    pub wire: String,
    pub member: String,
    pub scalar: Scalar,
    pub list: bool,
    pub pipe_delimited: bool,
    pub required: bool,
    /// Texts that it never has here.
    pub except: Vec<String>,
}

/// One operation at one address: what a request there means, and how it is answered.
#[derive(Clone, Debug)]
pub struct Exposed {
    pub(crate) key: String,
    /// The key of its binding in a description.
    pub(crate) binding: String,
    pub(crate) method: Method,
    pub(crate) place: Place,
    pub(crate) slots: Vec<Slot>,
    pub(crate) body: Body,
    /// At least one member must arrive in the body.
    pub(crate) body_required: bool,
    /// Minimum size of a split body even if every parameter is supplied.
    pub(crate) body_minimum: Option<u64>,
    /// A request that says nothing is `{}`, and not a call without input.
    pub(crate) nothing_is_empty: bool,
    /// Where the input's own schema stands, once references are followed.
    pub(crate) input: Option<String>,
    /// The operation never gives a value.
    pub(crate) void: bool,
}

/// Operations of one document at addresses that cannot be mistaken for one another. An
/// operation can have several, and each has a binding of its own. The first is preferred.
#[derive(Clone, Debug)]
pub struct Exposures {
    pub(crate) document: ConformantDocument,
    pub(crate) all: Vec<Exposed>,
    notes: Vec<String>,
}

/// What stands at a method and a path.
#[derive(Clone, Debug)]
pub enum Found<'a> {
    /// This operation.
    One(&'a Exposed),
    /// The path is there for these methods only, each once: the content of an `Allow` field.
    Method(Vec<&'a Method>),
    /// Nothing, or a request that fits two operations and so reaches neither.
    Nothing,
}

impl Exposures {
    /// Checks every place, and gives every reason at once why this set is not offered. Every
    /// schema comes from this document. Nothing is fetched.
    /// `accept` holds for all operations, as [`Place::accept`] does for one.
    pub fn new<'a>(
        document: &ConformantDocument,
        places: impl IntoIterator<Item = (&'a str, Place)>,
        accept: &[Loss],
    ) -> Result<Self, Vec<Unfit>> {
        let (mut all, mut wrong, mut notes) = (Vec::<Exposed>::new(), vec![], vec![]);
        for (key, mut place) in places {
            place.accept.extend(accept);
            let mut check = Check {
                key,
                accept: place.accept.clone(),
                tried: vec![],
                wrong: vec![],
                notes: vec![],
            };
            let one = check.build(document, place);
            wrong.append(&mut check.wrong);
            notes.append(&mut check.notes);
            let before = all.iter().filter(|other| other.key == key).count();
            let one = one.map(|one| match before {
                0 => one,
                _ => Exposed {
                    binding: format!("{}-{}", one.binding, before + 1),
                    ..one
                },
            });
            all.extend(one);
        }
        for at in 0..all.len() {
            for other in 0..at {
                let (one, two) = (&all[other], &all[at]);
                if let Some(why) = dispute(&Side::of(one, ""), &Side::of(two, ""), true) {
                    wrong.push(Unfit::all(Limit::Mapping, why));
                } else if one.path() != two.path() && one_path(one.path(), two.path()) {
                    let why = format!(
                        "{} at {} and {} at {} have one path. Give its fields the same names",
                        one.key,
                        one.path(),
                        two.key,
                        two.path()
                    );
                    wrong.push(Unfit::all(Limit::OpenApi, why));
                } else if one.method == two.method {
                    for (template, fixed) in [(one, two), (two, one)] {
                        let path = fixed.path();
                        if !path.contains('{') && fits(template.path(), path).is_some() {
                            notes.push(format!(
                                "{}: a caller cannot ask for what {path} says, as {} stands there",
                                template.key, fixed.key
                            ));
                        }
                    }
                }
            }
        }
        match wrong.is_empty() {
            true => Ok(Self {
                document: document.clone(),
                all,
                notes,
            }),
            false => Err(wrong),
        }
    }
    /// The operations, in the order given.
    pub fn iter(&self) -> impl Iterator<Item = &Exposed> {
        self.all.iter()
    }
    /// The operation of this key, at its first address.
    pub fn get(&self, operation: &str) -> Option<&Exposed> {
        self.all.iter().find(|one| one.key == operation)
    }
    /// Every accepted loss, and every value that callers cannot send here. None of it is
    /// wrong by itself.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }
    /// For a host without a router of its own. `path` is what follows the mount point, as
    /// it was sent. A host that answers HEAD looks for GET here.
    pub fn find(&self, method: &Method, path: &str) -> Found<'_> {
        let there: Vec<_> = self
            .all
            .iter()
            .filter(|one| one.holds(path).is_some())
            .collect();
        match there
            .iter()
            .filter(|one| one.method == *method)
            .max_by_key(|one| fixed(&one.place.path))
        {
            Some(one) => Found::One(one),
            None if there.is_empty() => Found::Nothing,
            None => {
                let mut methods = Vec::new();
                for one in there {
                    if !methods.contains(&&one.method) {
                        methods.push(&one.method);
                    }
                }
                Found::Method(methods)
            }
        }
    }
    /// The addresses as plain data, for [`crate::reassigned`]. `mount` stands before each
    /// path, and `owner` before each key, so that two applications stay apart.
    pub fn targets(&self, mount: &str, owner: &str) -> Vec<Target> {
        let target = |one: &Exposed| Target {
            method: one.method.to_string(),
            path: format!("{mount}{}", one.place.path),
            what: format!("{owner}{}", one.key),
            except: (one.slots.iter().filter(|slot| slot.at == At::Path))
                .flat_map(|slot| {
                    slot.except
                        .iter()
                        .map(|text| (slot.wire.clone(), text.clone()))
                })
                .collect(),
        };
        self.all.iter().map(target).collect()
    }
}

impl Exposed {
    /// The operation's key.
    pub fn operation(&self) -> &str {
        &self.key
    }
    /// The method.
    pub fn method(&self) -> &Method {
        &self.method
    }
    /// The path as OpenAPI writes it, without what the host puts before it.
    pub fn path(&self) -> &str {
        &self.place.path
    }
    /// Whether an answer holds several values, one after the other.
    pub fn several(&self) -> bool {
        self.place.stream.is_some()
    }
    /// Whether a field of the path never holds this text here.
    pub(crate) fn excludes(&self, field: &str, text: &str) -> bool {
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.at == At::Path && slot.wire == field);
        slot.is_some_and(|slot| {
            slot.scalar.read(text).is_none() || slot.except.iter().any(|it| it == text)
        })
    }
    /// The key of its binding in the description: `<operation>.http`, and `-2` and so on after
    /// it for further addresses.
    pub fn binding(&self) -> &str {
        &self.binding
    }
    /// What the fields hold in this path, as it was sent, unless one of them is excepted.
    pub(crate) fn holds<'a>(&self, path: &'a str) -> Option<Vec<&'a str>> {
        let held = fits(&self.place.path, path)?;
        let mut fields = self
            .slots
            .iter()
            .filter(|slot| slot.at == At::Path)
            .zip(&held);
        let excepted =
            fields.any(|(slot, raw)| decoded(raw).is_some_and(|text| slot.except.contains(&text)));
        (!excepted).then_some(held)
    }
}

/// Collects what is wrong with one place.
struct Check<'a> {
    key: &'a str,
    accept: Vec<Loss>,
    /// Members that were given a place, also where it does not work out.
    tried: Vec<String>,
    wrong: Vec<Unfit>,
    notes: Vec<String>,
}

impl Check<'_> {
    fn no(&mut self, limit: Limit, why: impl Into<String>) {
        self.wrong.push(Unfit::new(self.key, limit, why));
    }
    fn note(&mut self, what: impl std::fmt::Display) {
        self.notes.push(format!("{}: {what}", self.key));
    }
    /// Refuses a loss, or names it where the author accepted it.
    fn loss(&mut self, loss: Loss, what: &str) {
        match self.accept.contains(&loss) {
            true => self.note(format!("accepted, {what}")),
            false => self.no(
                Limit::Kind,
                format!("{what}. Accept Loss::{loss:?}, or choose another place"),
            ),
        }
    }
    /// Refuses a member that is not found: the author's slip, or out of this package's sight.
    fn unnamed(&mut self, shape: &Shape, member: &str, slip: String) {
        match shape
            .hidden
            .as_ref()
            .filter(|_| !shape.members.contains_key(member))
        {
            Some(why) => self.no(Limit::Package, format!("{member} is not found: {why}")),
            None => self.no(Limit::Mapping, slip),
        }
    }
    fn slot(&mut self, shape: &Shape, slots: &mut Vec<Slot>, at: At, wire: &str, member: &str) {
        let same = |a: &str, b: &str| a == b || (at == At::Header && a.eq_ignore_ascii_case(b));
        if slots
            .iter()
            .any(|slot| slot.at == at && same(&slot.wire, wire))
        {
            self.no(
                Limit::Mapping,
                format!("the {} has {wire} twice", at.name()),
            );
        }
        if self.tried.iter().any(|name| name == member) {
            self.no(Limit::Package, format!("{member} has two places"));
        }
        self.tried.push(member.to_owned());
        if let Some((limit, why)) = unsendable(wire).filter(|_| at == At::Header) {
            self.no(
                limit,
                format!("{member} cannot be the header field {wire}: {why}"),
            );
        }
        let Member {
            scalar,
            list,
            blank,
            gaps,
        } = match shape.members.get(member) {
            Some(Ok(member)) => *member,
            Some(Err(why)) => {
                return self.no(
                    Limit::Package,
                    format!("{member} cannot stand in the {}: {why}", at.name()),
                );
            }
            None => {
                return self.unnamed(
                    shape,
                    member,
                    format!("the input's schema does not name {member}"),
                );
            }
        };
        let required = shape.required.iter().any(|name| name == member);
        if list && at != At::Query {
            self.no(
                Limit::Package,
                format!("{member} is a list, which stands in the query or the body only"),
            );
        }
        if at == At::Path && !required {
            self.no(
                Limit::OpenApi,
                format!("{member} is optional, and a path cannot leave it out"),
            );
        } else if gaps {
            self.loss(Loss::Blank, &format!("a null inside {member} is left out"));
        } else if blank && !required {
            let what = if list {
                "null and an empty list"
            } else {
                "null"
            };
            self.loss(
                Loss::Blank,
                &format!("{what} as {member} arrive as left out"),
            );
        } else if blank {
            self.note(format!("callers cannot send {member} without a value in it: it is refused before anything is sent"));
        }
        if at == At::Path && scalar == Scalar::String {
            self.note(format!("callers cannot send {member} as an empty text, as . or as ..: it is refused before anything is sent"));
        }
        if at == At::Header && scalar == Scalar::String {
            self.note(format!(
                "callers can send {member} only as a text that a header field can hold"
            ));
        }
        let (wire, member) = (wire.to_owned(), member.to_owned());
        slots.push(Slot {
            at,
            wire,
            member,
            scalar,
            list,
            pipe_delimited: false,
            required,
            except: vec![],
        });
    }

    fn build(&mut self, document: &ConformantDocument, place: Place) -> Option<Exposed> {
        let Some(operation) = document.operation(self.key) else {
            self.no(Limit::Mapping, "the document has no such operation");
            return None;
        };
        const METHODS: [&str; 5] = ["GET", "PUT", "POST", "DELETE", "PATCH"];
        if !METHODS.contains(&&*place.method) {
            let why = match &*place.method {
                "HEAD" => "an answer to HEAD has no content, so it carries no result. The host can answer it as its GET, without the content".into(),
                "OPTIONS" | "TRACE" => format!("{} asks about an address, and calls no operation", place.method),
                other => format!("the method is {other}, and must be GET, PUT, POST, DELETE or PATCH"),
            };
            self.no(Limit::Package, why);
            return None;
        }
        let method = place.method.parse::<Method>().expect("one of five");
        let shape = Shape::read(document, self.key);
        let mut slots = Vec::new();
        for field in fields(&place.path).unwrap_or_else(|why| {
            self.no(Limit::Package, format!("{}: {why}", place.path));
            vec![]
        }) {
            let member = place
                .path_members
                .iter()
                .find(|(wire, _)| wire == field)
                .map_or(field, |(_, member)| member.as_str());
            self.slot(&shape, &mut slots, At::Path, field, member);
        }
        for (name, member) in &place.query {
            self.slot(&shape, &mut slots, At::Query, name, member);
        }
        for (field, member) in &place.header {
            self.slot(&shape, &mut slots, At::Header, field, member);
        }
        for (member, texts) in &place.except {
            let text = |slot: &&mut Slot| {
                slot.member == *member && slot.at == At::Path && slot.scalar == Scalar::String
            };
            match slots.iter_mut().find(text) {
                Some(slot) => slot.except.extend(texts.iter().cloned()),
                None => self.unnamed(
                    &shape,
                    member,
                    format!("it excepts texts of {member}, which is no text in the path"),
                ),
            }
        }
        let body = self.body(&place, &method, &shape, &mut slots);
        self.statuses(&place, body != Body::Nothing);
        if place.request != Representation::Json || place.response != Representation::Json {
            let op = document
                .value()
                .get("operations")
                .and_then(|ops| ops.get(self.key))
                .expect("checked");
            if place.request != Representation::Json && (body != Body::Whole || !slots.is_empty()) {
                self.no(
                    Limit::Package,
                    "text and binary need the whole input as the body",
                );
            }
            if place.response != Representation::Json
                && (place.stream.is_some() || !place.outcomes.is_empty())
            {
                self.no(
                    Limit::Package,
                    "text and binary answers need a single success without mapped failure values",
                );
            }
            for (name, representation) in [("input", place.request), ("output", place.response)] {
                if let Err(why) = representation.check(op.get(name)) {
                    self.no(Limit::Package, format!("{name}: {why}"));
                }
            }
        }
        // Then a request that says nothing stands for two calls.
        let open = !shape.none && shape.required.is_empty() && shape.hidden.is_none();
        let nothing_is_empty = open && !matches!(body, Body::Rest | Body::Whole);
        if nothing_is_empty {
            self.loss(Loss::NoInput, "a call without input arrives with {}");
        }
        let void = operation
            .output()
            .is_some_and(|it| it.json().view().as_bool() == Some(false));
        if void && (place.stream.is_some() || !place.outcomes.is_empty()) {
            self.no(
                Limit::Mapping,
                "it is said to give several values, or one with a failure status, and its output allows none",
            );
        }
        let placed = |name: &String| slots.iter().any(|slot| slot.member == *name);
        // Each slot accounts for at most one distinct property. An optional
        // slot can still supply one, so subtract it too. With no required
        // members a call without input must remain possible.
        let body_minimum = if body == Body::Rest && !slots.is_empty() {
            shape
                .stands_at
                .as_deref()
                .and_then(|at| document.value().at(at))
                .and_then(|input| input.get("minProperties")?.as_number()?.to_u64())
                .map(|minimum| minimum.saturating_sub(slots.len() as u64))
        } else {
            None
        };
        let body_required = match &body {
            Body::Member(member) => shape.required.contains(member),
            Body::Rest => {
                shape.object
                    && (!shape.required.iter().all(placed)
                        || (!shape.required.is_empty() && body_minimum.is_some_and(|n| n > 0)))
            }
            _ => false,
        };
        Some(Exposed {
            key: self.key.to_owned(),
            binding: format!("{}.http", self.key),
            body_required,
            body_minimum,
            method,
            slots,
            body,
            nothing_is_empty,
            input: shape.stands_at,
            void,
            place,
        })
    }

    /// Where the members go that have no place of their own.
    fn body(
        &mut self,
        place: &Place,
        method: &Method,
        shape: &Shape,
        slots: &mut Vec<Slot>,
    ) -> Body {
        let without = matches!(*method, Method::GET | Method::DELETE);
        let left: Vec<_> = shape
            .members
            .keys()
            .filter(|name| !self.tried.contains(name))
            .cloned()
            .collect();
        let body = match &place.body {
            Some(body) => body.clone(),
            None if without => {
                for name in &left {
                    self.slot(shape, slots, At::Query, name, name);
                }
                Body::Nothing
            }
            None if shape.none => Body::Nothing,
            None if self.tried.is_empty() => Body::Whole,
            None if left.is_empty() && shape.closed => Body::Nothing,
            None => Body::Rest,
        };
        if let Body::Member(member) = &body {
            if self.tried.contains(member) || !shape.members.contains_key(member) {
                self.unnamed(
                    shape,
                    member,
                    format!("{member} is no member that the body can hold alone"),
                );
            }
            self.tried.push(member.clone());
        }
        if without && body != Body::Nothing {
            self.no(
                Limit::OpenApi,
                format!("a body with {method} has no meaning that callers can rely on"),
            );
        }
        if matches!(body, Body::Rest | Body::Whole) {
            if let Some(why) = shape
                .hidden
                .as_ref()
                .filter(|_| body == Body::Rest && !shape.object)
            {
                self.no(
                    Limit::Package,
                    format!(
                        "its members are spread over the request, and not all can be seen: {why}"
                    ),
                );
            } else if body == Body::Rest && !shape.object {
                self.no(
                    Limit::Kind,
                    "its members are spread over the request, and its input need not be an object",
                );
            }
            return if body == Body::Whole && shape.object {
                Body::Rest
            } else {
                body
            };
        }
        let any = (!shape.object).then(|| match shape.stands_at {
            None => "the operation states no input".to_owned(),
            Some(_) => "the input need not be an object".to_owned(),
        });
        if let Some(why) = shape.hidden.clone().or(any).filter(|_| !shape.none) {
            self.no(
                Limit::Package,
                format!("not all members of its input can be seen, so none may be missed: {why}"),
            );
        } else if !shape.closed && !shape.none {
            self.note("a member that the input's schema does not name is left out");
        }
        for name in shape
            .required
            .iter()
            .filter(|name| !self.tried.contains(name))
            .cloned()
            .collect::<Vec<_>>()
        {
            self.no(
                Limit::Mapping,
                format!("it needs {name}, which has no place in the request"),
            );
        }
        let optional =
            |name: &&String| !self.tried.contains(name) && !shape.required.contains(name);
        let optional: Vec<_> = shape
            .members
            .keys()
            .filter(optional)
            .map(|name| name.as_str())
            .collect();
        if !optional.is_empty() {
            let what = format!("callers cannot give {}", optional.join(", "));
            self.loss(Loss::Members, &what);
        }
        body
    }

    fn statuses(&mut self, place: &Place, has_body: bool) {
        let value = |status: &u16| matches!(status, 200..=203 | 207..=299);
        if !value(&place.success) {
            self.no(
                Limit::Kind,
                "a value needs a success status from 200 to 299, and not 204, 205 or 206",
            );
        }
        if !value(&place.empty) && !matches!(place.empty, 204 | 205) {
            self.no(
                Limit::Kind,
                "a success without a value needs a status from 200 to 299, and not 206",
            );
        }
        if place.success == place.empty {
            // The kind ends an answer without the value that its status announces.
            self.no(
                Limit::Kind,
                format!("{} cannot stand for a value and for none", place.empty),
            );
        }
        if let Some(status) = place
            .outcomes
            .iter()
            .find(|status| !matches!(status, 400 | 402..=406 | 408..=599))
        {
            self.no(Limit::Kind, format!("{status} cannot come with a value: it is no failure status, or callers read it as a sign-in"));
        }
        for (key, _) in &place.fails {
            let range = matches!(&**key, "4XX" | "5XX" | "default");
            let status = key.parse::<u16>().is_ok_and(|status| {
                // As OpenAPI writes it, so neither `+404` nor `0404`.
                (400..600).contains(&status) && key.len() == 3 && !place.outcomes.contains(&status)
            });
            // The exact status is read before a range, by OpenAPI and by the kind. So this
            // is allowed, and `Exposed::declares` keeps failures away from that status.
            for status in place.outcomes.iter().filter(|_| range) {
                if covers(key, *status) {
                    self.note(format!(
                        "{status} comes with a value, so no failure stated by {key} can have it"
                    ));
                }
            }
            if !range && !status {
                self.no(Limit::Mapping, format!("{key} is no failure: a status from 400 to 599, 4XX, 5XX or default, and not one of its values"));
            }
        }
        for (status, _) in refusals(has_body, !place.except.is_empty()) {
            if place.outcomes.contains(&status) {
                self.no(
                    Limit::Package,
                    format!(
                        "{status} refuses a request here, and callers would read that as a value"
                    ),
                );
            }
        }
    }
}

/// Why no member can be this header field, if none can.
fn unsendable(name: &str) -> Option<(Limit, &'static str)> {
    let lower = name.to_ascii_lowercase();
    Some(match &*lower {
        "accept" | "content-type" | "authorization" => {
            (Limit::OpenApi, "OpenAPI ignores a parameter of that name")
        }
        "accept-encoding" | "content-length" => (
            Limit::Kind,
            "the request states it itself, and a value for it cannot be sent (OA31-104)",
        ),
        "connection" | "keep-alive" | "host" | "transfer-encoding" | "te" | "trailer"
        | "upgrade" | "expect" => (
            Limit::Kind,
            "it belongs to the connection, and a value for it cannot be sent (OA31-108)",
        ),
        _ if lower.starts_with("proxy-") => (
            Limit::Kind,
            "it belongs to a proxy, and a value for it cannot be sent (OA31-108)",
        ),
        "content-encoding" => (
            Limit::Package,
            "it decides how the body is sent, and this package reads a body without a coding",
        ),
        _ if http::HeaderName::from_bytes(lower.as_bytes()).is_err() => {
            (Limit::Mapping, "that is no name of a field")
        }
        _ => return None,
    })
}

/// The statuses that refuse a request before the host has its input, and what each says.
pub(crate) fn refusals(has_body: bool, excepts: bool) -> impl Iterator<Item = (u16, &'static str)> {
    let all = [
        (
            400,
            "The request does not say what this operation takes",
            true,
        ),
        (404, "Nothing stands at this address", excepts),
        (
            415,
            "The body has an unsupported media type or content coding",
            has_body,
        ),
    ];
    all.into_iter()
        .filter(|(_, _, can)| *can)
        .map(|(status, text, _)| (status, text))
}

impl Place {
    /// Whether one of the stated failures covers this status.
    pub(crate) fn declares(&self, status: u16) -> bool {
        self.fails.iter().any(|(key, _)| covers(key, status))
    }
}

/// Whether a key of an OpenAPI Responses Object speaks of this status.
fn covers(key: &str, status: u16) -> bool {
    key == "default" || key == format!("{}XX", status / 100) || key == status.to_string()
}
