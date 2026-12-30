//! Places checked against the operations of a document.
use crate::{
    At, Limit, Logins, Loss, Place, Representation, Target, Unfit,
    declared::{Declared, Reason, covers},
    existing::compare::{Schemas, holds},
    parameters::{Codec, Key, Written, clashes},
    place::{Body, Carries, Entry, Form},
    schemas::{component, token},
    shape::{Member, Shape},
    split::{Placed, Split},
    targets::{Side, dispute},
    text::{Bit, Scalar, Texts, bits, decoded, fields, fits, fixed, one_path, query_text, says},
};
use dynamic_openapi_client::inspect;
use http::{HeaderName, Method};
use openbindings::{ConformantDocument, JsonRef};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Debug)]
pub(crate) struct Slot {
    pub at: At,
    pub wire: String,
    pub member: String,
    pub value: Texts,
    pub codec: Codec,
    pub required: bool,
    /// Texts that it never has here.
    pub except: Vec<String>,
}

/// A member of the output that stands in the header of a success.
#[derive(Clone, Debug)]
pub(crate) struct Told {
    pub field: HeaderName,
    pub member: String,
    pub required: bool,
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
    /// Pairs of the query that every request has here, decoded.
    pub(crate) fixed: Vec<(String, String)>,
    pub(crate) body: Body,
    /// At least one member must arrive in the body.
    pub(crate) body_required: bool,
    /// The members with places of their own, where the input has such.
    pub(crate) placed: Option<Placed>,
    /// A request that says nothing is `{}`, and not a call without input.
    pub(crate) nothing_is_empty: bool,
    /// Where the input's own schema stands, once references are followed.
    pub(crate) input: Option<String>,
    /// The API keys that a caller can put into the query here.
    pub(crate) keys: Vec<Key>,
    /// The API keys in the header and in cookies.
    pub(crate) other_keys: Vec<(At, Key)>,
    /// No success with a value is described.
    pub(crate) void: bool,
    /// No success without a value is described.
    pub(crate) full: bool,
    pub(crate) told: Vec<Told>,
    /// The output without its members in the header, where a new address has such.
    pub(crate) parted: Option<Placed>,
    /// The failures that the description declares.
    pub(crate) declared: Vec<Declared>,
    /// How each refusal of this package is written, or why it cannot be.
    pub(crate) reasons: BTreeMap<u16, Result<Reason, String>>,
}

/// Operations of one document at addresses that cannot be mistaken for one another. An
/// operation can have several, and each has a binding of its own. The first is preferred.
#[derive(Clone, Debug)]
pub struct Exposures {
    pub(crate) document: ConformantDocument,
    pub(crate) all: Vec<Exposed>,
    pub(crate) logins: Logins,
    pub(crate) notes: Vec<String>,
}

/// What stands at a method and a path.
///
/// Every case is here, so a host can match them all without a fallback.
#[derive(Clone, Debug)]
pub enum Found<T> {
    /// This operation.
    One(T),
    /// The path is there for these methods only, each once. The host answers 405 with them in
    /// `Allow`. HEAD and OPTIONS are among them only if the set itself has them, so a host that
    /// answers one of these adds it, such as HEAD beside every GET (RFC 9110 §9.1).
    Method(Vec<Method>),
    /// Nothing, or a request that fits two operations and so reaches neither.
    Nothing,
}
impl<T> Found<T> {
    /// The operation alone, for a host that has other routes to look at next.
    pub fn one(self) -> Option<T> {
        match self {
            Self::One(one) => Some(one),
            _ => None,
        }
    }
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
                existing: place.existing,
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
                        if !path.contains('{') && template.writes(path) {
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
                logins: Logins::default(),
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
    /// it was sent. Capital letters in a method count (RFC 9110 §9.1). A host that answers HEAD as
    /// its GET looks for HEAD first, as an operation can stand there, and then for GET.
    pub fn find(&self, method: &Method, path: &str) -> Found<&Exposed> {
        self.find_among(method, path, |_| true)
    }
    /// The same among those that `serves` takes for this path.
    pub(crate) fn find_among(
        &self,
        method: &Method,
        path: &str,
        serves: impl Fn(&Exposed) -> bool,
    ) -> Found<&Exposed> {
        let there: Vec<_> = self
            .all
            .iter()
            .filter(|one| one.holds(path).is_some() && serves(one))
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
                    if !methods.contains(&one.method) {
                        methods.push(one.method.clone());
                    }
                }
                Found::Method(methods)
            }
        }
    }
    /// The addresses as plain data, for [`crate::reassigned`]. `mount` stands before each
    /// path, and `owner` is the host's mark for the application that has them.
    pub fn targets(&self, mount: &str, owner: &str) -> Vec<Target> {
        let target = |one: &Exposed| Target {
            method: one.method.to_string(),
            path: format!("{mount}{}", one.place.path),
            owner: owner.to_owned(),
            operation: one.key.clone(),
            reserved: vec![],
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
    /// Its key in the Paths Object: the path, with a query that belongs to the address.
    pub(crate) fn paths_key(&self) -> String {
        format!("{}{}", self.place.path, self.place.tail)
    }
    /// Whether an answer holds several values, one after the other. With
    /// [`Place::also_respond_as`] that is the preferred representation, and
    /// [`crate::Reply::several`] speaks of the chosen one.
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
            // Any other style puts more into the path than the value's own text.
            let simple = slot.codec.written == Written::Simple;
            let other = matches!(slot.value, Texts::One(scalar) if scalar.read(text).is_none());
            simple && other || slot.except.iter().any(|it| it == text)
        })
    }
    /// Whether callers write this path for some values of its fields. They percent-encode a
    /// delimiter in a text, so the text `a,z` never meets a fixed `a,z`.
    fn writes(&self, path: &str) -> bool {
        let slots = self.slots.iter().filter(|slot| slot.at == At::Path);
        fits(&self.place.path, path).is_some_and(|held| {
            slots.zip(&held).all(|(slot, raw)| {
                let mut pieces = says(raw).0.into_iter();
                pieces.all(|it| slot.codec.writes(&slot.value, it))
            })
        })
    }
    /// The key of its binding in the description: `<operation>.http`, and `-2` and so on after
    /// it for further addresses.
    pub fn binding(&self) -> &str {
        &self.binding
    }
    /// What the fields hold in this path, as it was sent, unless one of them is excepted.
    pub(crate) fn holds<'a>(&self, path: &'a str) -> Option<Vec<Cow<'a, str>>> {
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

/// What an input says beyond the schemas of its members, where each has a place of its own.
fn beyond(split: &Split) -> Vec<String> {
    let more = split.members.keys();
    let more = more.map(|name| format!("rules for {name} beside its own schema"));
    split.lost.keys().cloned().chain(more).collect()
}
/// The same for an input that is the native request: of its parts together, and of the members
/// of each part.
fn native(document: &ConformantDocument, input: &str) -> Vec<String> {
    let said = |at: String| {
        let placed = Placed::apart(&Shape::at(document, at));
        placed.map(|it| beyond(&it.split(document, &mut |_| None)))
    };
    let mut all = said(input.to_owned()).unwrap_or_default();
    for part in ["path", "query", "querystring", "header", "cookie"] {
        let inner = said(format!("{input}/properties/{part}"));
        let inner = inner.into_iter().flatten();
        all.extend(inner.map(|what| format!("{what} in {part}")));
    }
    all
}

/// Collects what is wrong with one place.
struct Check<'a> {
    key: &'a str,
    accept: Vec<Loss>,
    existing: bool,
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
        self.loses(Limit::Kind, loss, what);
    }
    fn loses(&mut self, limit: Limit, loss: Loss, what: &str) {
        match self.accept.contains(&loss) {
            true => self.note(format!("accepted, {what}")),
            false => {
                let way = match self.existing {
                    true => " to mount it",
                    false => ", or choose another place",
                };
                self.no(limit, format!("{what}. Accept Loss::{loss:?}{way}"));
            }
        }
    }
    /// Names what an existing binding's request does not say of the input. Nothing is lost by
    /// it: the source is somebody else's, and the host checks the input in any case.
    fn unsaid(&mut self, what: Vec<String>) {
        if !what.is_empty() {
            self.note(format!(
                "the request does not say the input's {}. The host's check of the input decides",
                what.join(", ")
            ));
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
    fn slot(&mut self, shape: &Shape, slots: &mut Vec<Slot>, at: At, entry: &Entry) {
        let (wire, member) = (&*entry.wire, &*entry.member);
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
        if at == At::Header && self.existing && wire.eq_ignore_ascii_case("cookie") {
            // OA31-072 sends its value as supplied, first in the field.
            self.note(format!(
                "{member} is the whole Cookie field, with every cookie that the caller sends"
            ));
        } else if let Some((limit, why)) = unsendable(wire).filter(|_| at == At::Header) {
            self.no(
                limit,
                format!("{member} cannot be the header field {wire}: {why}"),
            );
        }
        let Member { value, blank, gaps } = match shape.members.get(member) {
            // JSON text says every value, `null` and an empty list included (OA31-063).
            Some(_) if entry.codec.written == Written::Json => Member {
                value: Texts::Json,
                blank: false,
                gaps: false,
            },
            Some(Ok(member)) => member.clone(),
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
        let required = shape.required.contains(member);
        // Callers do not choose what a binding itself puts there.
        let own = !shape.made.iter().any(|name| name == member);
        let codec = entry.codec;
        // Under text content null has no form at all, so nothing stands for it (OA31-063).
        let blank = match blank && codec.written == Written::Text {
            true => {
                self.note(format!(
                    "callers cannot send {member} as null: it is refused before anything is sent"
                ));
                false
            }
            false => blank,
        };
        let text = value == Texts::One(Scalar::String);
        let unstyled = match &value {
            _ if codec.chosen => None,
            Texts::List(_) if at != At::Query => Some("a list"),
            Texts::Object(_) => Some("an object"),
            _ => None,
        };
        if let Some(what) = unstyled {
            self.no(
                Limit::Package,
                format!(
                    "{member} is {what}, which needs a style in the {} that says how it is written, such as Style::json() or another in {}",
                    at.name(),
                    match at {
                        At::Path => "Place::path_as",
                        At::Query => "Place::query_as",
                        At::Header => "Place::header_as",
                        _ => "Place::cookie_as",
                    }
                ),
            );
        } else if let Err(why) = codec.fits(at, &value) {
            self.no(
                Limit::OpenApi,
                format!("{member} cannot stand in the {} so: {why}", at.name()),
            );
        } else {
            for what in codec.unsent(at, &value).into_iter().filter(|_| own) {
                self.note(format!(
                    "callers cannot send {member} {what}: it is refused before anything is sent"
                ));
            }
        }
        self.names(at, wire, member, codec, &value);
        let texts = match &value {
            Texts::One(it) | Texts::List(it) => *it == Scalar::String,
            Texts::Object(keys) => {
                keys.others == Some(Scalar::String)
                    || keys.fields.values().any(|it| *it == Scalar::String)
            }
            Texts::Json => false,
        };
        if codec.reserved && texts {
            self.loss(
                Loss::Escapes,
                &format!("a percent sign with two hex digits in {member} arrives as the character that it stands for, and is answered with 400 where the octets are no UTF-8"),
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
            let what = match value {
                Texts::List(_) => "null and an empty list",
                Texts::Object(_) => "null and an empty object",
                _ => "null",
            };
            self.loss(
                Loss::Blank,
                &format!("{what} as {member} arrive as left out"),
            );
        } else if blank {
            self.note(format!("callers cannot send {member} without a value in it: it is refused before anything is sent"));
        }
        if at == At::Header && !required && wire.eq_ignore_ascii_case("user-agent") {
            // OA31-112 leaves that text to the implementation.
            self.note(format!("a caller's HTTP can send a text of its own as {wire}. It arrives as {member} where the caller gave none"));
        }
        if own && at == At::Header {
            if text {
                self.note(format!(
                    "callers can send {member} only as a text that a header field can hold"
                ));
            } else if texts || matches!(value, Texts::Object(_) | Texts::Json) {
                self.note(format!("callers can send {member} only if a header field can hold every text in it: anything else is refused before it is sent"));
            }
        }
        if let Texts::Object(keys) = &value
            && !keys.closed
            && keys.others.is_none()
        {
            let names: Vec<_> = keys.fields.keys().map(String::as_str).collect();
            self.note(format!("the schema of {member} allows more members than it names, and says no type for them that a text can hold. Of {member}, only {} can be read, and a request with any other member is answered with 400", names.join(", ")));
        }
        let (wire, member) = (wire.to_owned(), member.to_owned());
        slots.push(Slot {
            at,
            wire,
            member,
            value,
            codec,
            required,
            except: vec![],
        });
    }

    /// Checks the names that stand in a cookie or in brackets.
    fn names(&mut self, at: At, wire: &str, member: &str, codec: Codec, value: &Texts) {
        let mut names = vec![wire];
        if let (Written::Cookie, Texts::Object(keys)) = (codec.written, value) {
            // An undeclared cookie of the site cannot be told from an undeclared member.
            if !keys.closed {
                self.no(Limit::Mapping, format!("{member} gives each of its members a cookie, so any other cookie could be one. Close its schema with additionalProperties: false"));
            }
            names = keys.fields.keys().map(|name| &**name).collect();
        }
        let token = |name: &&&str| http::HeaderName::from_bytes(name.as_bytes()).is_ok();
        if at == At::Cookie
            && let Some(name) = names.iter().find(|name| !token(name))
        {
            let why = format!("{member} cannot be the cookie {name}: that is no name of a cookie");
            self.no(Limit::Mapping, why);
        }
        if codec.written == Written::DeepObject {
            let mut inner = vec![wire];
            if let Texts::Object(keys) = value {
                inner.extend(keys.fields.keys().map(|name| &**name));
            }
            if let Some(name) = inner.iter().find(|name| name.contains(['[', ']'])) {
                let why = format!(
                    "{member} cannot stand in deepObject: {name} has a bracket, which is the delimiter there"
                );
                self.no(Limit::Kind, why);
            }
        }
    }

    /// Names what a field of the path cannot hold, and refuses a part of the path whose fields
    /// nobody can tell apart.
    fn parts(&mut self, path: &str, slots: &[Slot], made: &[String]) {
        for part in path.split('/') {
            for bit in bits(part) {
                let field = |slot: &&Slot| {
                    slot.at == At::Path
                        && bit == Bit::Field(&slot.wire)
                        && !made.contains(&slot.member)
                };
                let Some(slot) = slots.iter().find(field) else {
                    continue;
                };
                let list = match slot.value {
                    Texts::One(Scalar::String) => false,
                    Texts::List(Scalar::String) => true,
                    _ => continue,
                };
                let write = |items: &[&str]| match slot.codec.written {
                    Written::Simple | Written::Text => Some(items.join(",")),
                    Written::Label if slot.codec.explode => Some(format!(".{}", items.join("."))),
                    Written::Label => Some(format!(".{}", items.join(","))),
                    _ => None,
                };
                // No field is empty, and no part of a path is "." or ".." (OA31-068).
                let barred = |items: &[&str]| {
                    write(items).is_some_and(|text| {
                        let whole = part.replacen(&format!("{{{}}}", slot.wire), &text, 1);
                        let whole = says(&whole).0;
                        text.is_empty() || [".", ".."].iter().any(|it| whole == says(it).0)
                    })
                };
                let texts = [("", "an empty text"), (".", "."), ("..", "..")];
                let texts = texts.iter().filter(|(text, _)| barred(&[*text]));
                let named = texts.map(|(_, name)| match list {
                    true => (*name).to_owned(),
                    false => format!("as {name}"),
                });
                let mut found: Vec<_> = named.collect();
                let Some(last) = found.pop() else {
                    continue;
                };
                let mut what = match found.is_empty() {
                    true => last,
                    false => format!("{} or {last}", found.join(", ")),
                };
                if list {
                    what = format!("with {what} as its one item");
                }
                if list && barred(&["", ""]) {
                    what.push_str(" or as two empty texts");
                }
                self.note(format!(
                    "callers cannot send {} {what}: it is refused before anything is sent",
                    slot.member
                ));
            }
            for three in bits(part).windows(3) {
                let [Bit::Field(name), Bit::Text(text), Bit::Field(_)] = three else {
                    continue;
                };
                let slot = slots
                    .iter()
                    .find(|slot| slot.at == At::Path && slot.wire == *name);
                if slot.is_some_and(|slot| {
                    says(text)
                        .0
                        .iter()
                        .all(|it| slot.codec.writes(&slot.value, *it))
                }) {
                    self.no(Limit::Mapping, format!("{path}: {{{name}}} can itself hold the text {text} that follows it, so nobody can tell where it ends. Put a character there that is percent-encoded in a value, such as a comma, or give the field a part of its own"));
                }
            }
        }
    }

    /// The pairs that a query in the address fixes.
    fn fixed(&mut self, place: &Place) -> Vec<(String, String)> {
        let mut found: Vec<(String, String)> = vec![];
        // No request has a fragment. The kind keeps it in the key only (OA31-091).
        let tail = place.tail.split('#').next().unwrap_or_default();
        let pairs = tail.strip_prefix('?').unwrap_or_default().split('&');
        for pair in pairs.filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let own = value.strip_prefix('{').and_then(|it| it.strip_suffix('}'));
            // Then the parameter's own pair stands there (OA31-091).
            if own == Some(name) && place.query.iter().any(|entry| entry.wire == name) {
                continue;
            }
            match (query_text(name), query_text(value)) {
                (Some(name), Some(_)) if found.iter().any(|(it, _)| *it == name) => self.no(
                    Limit::Package,
                    format!("the query of the path has {name} twice"),
                ),
                (Some(name), Some(value)) => found.push((name, value)),
                _ => self.no(
                    Limit::Package,
                    format!("{pair} in the query of the path is no fixed text. A member of the query has its place with Place::query"),
                ),
            }
        }
        found
    }

    fn build(&mut self, document: &ConformantDocument, mut place: Place) -> Option<Exposed> {
        let Some(operation) = document.operation(self.key) else {
            self.no(Limit::Mapping, "the document has no such operation");
            return None;
        };
        let method = self.method(&place.method)?;
        let (head, query) = (method == Method::HEAD, method == QUERY);
        let read = || Shape::read(document, self.key);
        let shape = place.shape.clone().unwrap_or_else(read);
        let mut slots = Vec::new();
        for why in &place.wrong {
            self.no(Limit::Package, why);
        }
        for field in fields(&place.path).unwrap_or_else(|why| {
            self.no(Limit::Package, format!("{}: {why}", place.path));
            vec![]
        }) {
            let own = Entry::new(field, field, Codec::usual(At::Path));
            let stated = place.path_members.iter().find(|it| it.wire == field);
            self.slot(&shape, &mut slots, At::Path, stated.unwrap_or(&own));
        }
        self.parts(&place.path, &slots, &shape.made);
        for (at, entry) in place.path_members.iter().enumerate() {
            let twice = place.path_members[..at]
                .iter()
                .any(|it| it.wire == entry.wire);
            if twice || !slots.iter().any(|slot| slot.wire == entry.wire) {
                let why = match twice {
                    true => "has two styles",
                    false => "has a style there, and the path has no field of that name",
                };
                self.no(Limit::Mapping, format!("{} {why}", entry.member));
            }
        }
        for entry in &place.query {
            self.slot(&shape, &mut slots, At::Query, entry);
        }
        for entry in &place.header {
            self.slot(&shape, &mut slots, At::Header, entry);
        }
        for entry in &place.cookie {
            self.slot(&shape, &mut slots, At::Cookie, entry);
        }
        for (member, texts) in &place.except {
            let text = |slot: &&mut Slot| {
                slot.member == *member
                    && slot.at == At::Path
                    && slot.value == Texts::One(Scalar::String)
                    && slot.codec.written == Written::Simple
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
        if method == Method::TRACE {
            self.trace(&slots, &body);
        }
        if query && body == Body::Nothing {
            self.no(
                Limit::Kind,
                "QUERY asks with its content (RFC 10008 §2, OA32-012), and nothing of the input stands in the body",
            );
        }
        let fixed = self.fixed(&place);
        for why in clashes(&slots, &fixed) {
            self.no(Limit::Mapping, why);
        }
        if !self.existing && !place.response_headers.is_empty() {
            place.carries = match head {
                true => Carries::Nothing,
                false => Carries::Rest,
            };
        }
        let void = operation
            .output()
            .is_some_and(|it| it.json().view().as_bool() == Some(false));
        if head && !self.existing {
            self.head(&place, void);
        }
        self.statuses(&place, body != Body::Nothing, void);
        let (told, parted) = self.told(document, &place);
        let (declared, reasons) = self.failures(document, &place, body != Body::Nothing);
        self.forms(document, &place);
        if place.request != Representation::Json || place.response != Representation::Json {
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
            let input = format!("/operations/{}/input", token(self.key));
            if let Err(why) = place.request.check(document.value().at(&input)) {
                self.no(Limit::Package, format!("input: {why}"));
            }
        }
        // Then a request that says nothing stands for two calls.
        let open = !shape.none && !shape.asks && shape.hidden.is_none();
        let nothing_is_empty = open && !query && !matches!(body, Body::Rest | Body::Whole);
        if nothing_is_empty {
            self.loss(Loss::NoInput, "a call without input arrives with {}");
        }
        if void && (place.stream.is_some() || place.negotiates() || !place.outcomes.is_empty()) {
            self.no(
                Limit::Mapping,
                "it is said to give several values, one with a failure status or one in several representations, and its output allows none",
            );
        }
        // The members of a native request are not those that the input's schema speaks of.
        if let Some(input) = shape.stands_at.as_ref().filter(|_| shape.native) {
            self.unsaid(native(document, input));
        }
        let input = shape.stands_at.clone();
        let input = input.filter(|_| shape.object && !shape.native);
        let mut spots: BTreeMap<_, _> = (slots.iter())
            .map(|slot| (slot.member.clone(), slot.at))
            .collect();
        if let Body::Member(member) = &body {
            spots.insert(member.clone(), At::Body);
        }
        spots.retain(|member, _| !shape.made.contains(member));
        let placed = input.map(|input| Placed {
            input,
            members: (spots.keys())
                .map(|member| (member.clone(), shape.required.contains(member)))
                .collect(),
            spots,
            rest: body == Body::Rest,
            least: (shape.required.iter())
                .filter(|name| !shape.made.contains(name))
                .count() as u64,
            most: (shape.closed).then_some((shape.members.len() - shape.made.len()) as u64),
        });
        let needs_body = placed.as_ref().is_some_and(|it| it.needs_body(document));
        let body_required = match &body {
            Body::Member(member) => shape.required.contains(member),
            // Unless every call says something, one without input must remain possible.
            Body::Rest => needs_body && shape.asks,
            _ => false,
        };
        if query && !body_required {
            let without = match &body {
                Body::Member(member) => Some(&**member),
                _ => (!shape.asks).then_some("input"),
            };
            if let Some(what) = without {
                self.note(format!(
                    "callers cannot leave out {what}, as QUERY always has content (RFC 10008 §2, OA32-012)"
                ));
            }
        }
        let body_required = body_required || query;
        let placed = placed.filter(|it| !it.members.is_empty());
        let split = placed.as_ref().map(|it| it.split(document, &mut |_| None));
        if let Some(mut split) = split {
            if needs_body && !body_required {
                let what = "need for a body beside other members";
                split.lost.insert(what.into(), Limit::OpenApi);
            }
            if self.existing {
                self.unsaid(beyond(&split));
                split.lost.clear();
            }
            self.crossing(&split, "request", "input");
        }
        Some(Exposed {
            key: self.key.to_owned(),
            binding: format!("{}.http", self.key),
            body_required,
            placed,
            method,
            slots,
            fixed,
            body,
            nothing_is_empty,
            input: shape.stands_at,
            keys: vec![],
            other_keys: vec![],
            void,
            // Callers read a success without content as an object then, and not as no value.
            full: place.carries != Carries::Whole,
            told,
            parted,
            declared,
            reasons,
            place,
        })
    }

    /// The method as it is sent. HTTP tells capital letters from small ones (RFC 9110 §9.1).
    fn method(&mut self, name: &str) -> Option<Method> {
        let Ok(method) = Method::from_bytes(name.as_bytes()) else {
            let why = format!("{name:?} is no method, which is one token (RFC 9110 §9.1)");
            self.no(Limit::Mapping, why);
            return None;
        };
        if method == Method::CONNECT {
            self.no(
                Limit::Kind,
                "CONNECT opens a tunnel and calls no operation (RFC 9110 §9.3.6, OA32-013)",
            );
            return None;
        }
        let upper = name.to_ascii_uppercase();
        if !has_field(name) && has_field(&upper) {
            self.note(format!(
                "the method {name} is another one than {upper}, as capital letters count (RFC 9110 §9.1). Many programs send {upper} instead"
            ));
        }
        Some(method)
    }

    /// What no TRACE request can have.
    fn trace(&mut self, slots: &[Slot], body: &Body) {
        let slots = slots.iter();
        let slots = slots.filter(|slot| matches!(slot.at, At::Header | At::Cookie));
        let mut held: Vec<_> = slots
            .map(|slot| format!("{} in the {}", slot.member, slot.at.name()))
            .collect();
        if *body != Body::Nothing {
            held.push("a body".into());
        }
        for what in held {
            let why = "the kind sends none with TRACE (OA31-109). RFC 9110 §9.3.8 forbids content and sensitive fields, and nothing tells which fields are sensitive";
            match self.existing {
                true => self.note(format!("callers cannot send {what}, as {why}")),
                false => self.no(Limit::Kind, format!("{what} cannot be sent: {why}")),
            }
        }
    }

    /// What no answer to HEAD can give.
    fn head(&mut self, place: &Place, void: bool) {
        let bare = "an answer to HEAD has no content (RFC 9110 §9.3.2, OA31-119)";
        let media = place.stream.is_some()
            || place.negotiates()
            || !place.outcomes.is_empty()
            || place.response != Representation::Json;
        if media {
            self.no(
                Limit::Kind,
                format!("{bare}, so it has no representation, no several values and no value with a failure status"),
            );
        }
        if !void && place.response_headers.is_empty() {
            self.no(
                Limit::Kind,
                format!("{bare}, so it carries no result. Give the operation the output false, or each member of its output a Place::response_header. A host can also answer HEAD as its GET, without the content"),
            );
        }
    }

    /// The representations of a success.
    fn forms(&mut self, document: &ConformantDocument, place: &Place) {
        let forms: Vec<_> = place.forms().collect();
        for (at, form) in forms.iter().enumerate() {
            if forms[..at].contains(form) {
                let why = format!("it states the representation {} twice", form.media());
                self.no(Limit::Mapping, why);
            }
            let Form::One(representation) = form else {
                continue;
            };
            let holds = output(document, self.key, &place.carries);
            if let Err(why) = representation.check(holds) {
                self.no(Limit::Package, format!("output: {why}"));
            }
            if place.stream.is_some() {
                let what = format!(
                    "an answer as {} beside several values fails after the call has run, if the operation gives none or several",
                    form.media()
                );
                self.loss(Loss::LateFailure, &what);
            }
        }
    }

    /// The members of the output that stand in the header, and what is left for the content.
    fn told(
        &mut self,
        document: &ConformantDocument,
        place: &Place,
    ) -> (Vec<Told>, Option<Placed>) {
        let mut told = Vec::<Told>::new();
        if place.response_headers.is_empty() {
            return (told, None);
        }
        if place.stream.is_some() {
            self.no(
                Limit::Mapping,
                "an answer with several values has one header, which cannot hold a member of each",
            );
        }
        let at = format!("/operations/{}/output", token(self.key));
        let shape = Shape::at(document, at);
        if !shape.object {
            let why = match &shape.hidden {
                Some(why) => format!(": {why}"),
                None => String::new(),
            };
            self.no(
                Limit::Mapping,
                format!("the output is not said to be an object, so no member of it can stand in the header{why}"),
            );
            return (told, None);
        }
        for (field, member) in &place.response_headers {
            if let Some((limit, why)) = unreceivable(field, place.negotiates()) {
                let why = format!("{member} cannot be the response header {field}: {why}");
                self.no(limit, why);
                continue;
            }
            let field = HeaderName::from_bytes(field.as_bytes()).expect("checked");
            if told.iter().any(|it| it.field == field) {
                let why = format!("the response has the header {field} twice");
                self.no(Limit::Mapping, why);
            }
            if told.iter().any(|it| it.member == *member) {
                self.no(
                    Limit::Package,
                    format!("{member} has two places in the response"),
                );
            }
            match shape.members.get(member) {
                None => self.unnamed(
                    &shape,
                    member,
                    format!("the output's schema does not name {member}"),
                ),
                Some(Ok(Member { value, blank, .. })) if *value == Texts::One(Scalar::String) => {
                    match (blank, self.existing) {
                        (true, true) => self.note(format!(
                            "a result with {member} as null cannot be answered, as a header field has no null"
                        )),
                        (true, false) => self.no(
                            Limit::Kind,
                            format!("{member} can be null, which no header field says"),
                        ),
                        _ => {}
                    }
                }
                // OA31-123 gives callers the field as a string.
                Some(_) => self.no(
                    Limit::Kind,
                    format!("{member} is not said to be a string, and callers read a header field as one"),
                ),
            }
            told.push(Told {
                required: shape.required.contains(member),
                field,
                member: member.clone(),
            });
        }
        if place.carries == Carries::Nothing && !self.existing {
            let all = shape.members.keys().chain(&shape.required);
            let left = all.filter(|name| !told.iter().any(|it| it.member == **name));
            let left: BTreeSet<_> = left.map(String::as_str).collect();
            if !left.is_empty() {
                let left = left.into_iter().collect::<Vec<_>>().join(", ");
                self.no(
                    Limit::Kind,
                    format!("an answer to HEAD has no content (RFC 9110 §9.3.2, OA31-119), so {left} needs a Place::response_header"),
                );
            }
            if !shape.closed || shape.hidden.is_some() {
                self.note("a result with a member that the output's schema does not name cannot be answered after the call has run, as an answer to HEAD has no content");
            }
        }
        let Some(input) = shape.stands_at.clone().filter(|_| !self.existing) else {
            return (told, None);
        };
        let members = told.iter().map(|it| (it.member.clone(), it.required));
        let parted = Placed {
            input,
            members: members.collect(),
            spots: (told.iter())
                .map(|it| (it.member.clone(), At::Header))
                .collect(),
            rest: place.carries == Carries::Rest,
            least: shape.required.len() as u64,
            most: shape.closed.then_some(shape.members.len() as u64),
        };
        let split = parted.split(document, &mut |_| None);
        self.crossing(&split, "answer", "output");
        (told, Some(parted))
    }

    /// Refuses what a schema says of members in several parts together, or names it where the
    /// author accepted it.
    fn crossing(&mut self, split: &Split, message: &str, whole: &str) {
        for (limit, who) in [
            (Limit::OpenApi, format!("no part of the {message} can say")),
            (
                Limit::Package,
                format!("this package finds no part of the {message} that can say"),
            ),
        ] {
            let these = split.lost.iter().filter(|(_, whose)| **whose == limit);
            let these: Vec<_> = these.map(|(name, _)| &**name).collect();
            if !these.is_empty() {
                let what = format!(
                    "{who} the {whole}'s {}, as the members stand in several parts",
                    these.join(", ")
                );
                self.loses(limit, Loss::Constraint, &what);
            }
        }
    }

    /// What a new description declares of failures, and how this package's own refusals are
    /// written so that they are what it declares.
    fn failures(
        &mut self,
        document: &ConformantDocument,
        place: &Place,
        has_body: bool,
    ) -> (Vec<Declared>, BTreeMap<u16, Result<Reason, String>>) {
        let (mut declared, mut reasons) = (vec![], BTreeMap::new());
        if self.existing {
            return (declared, reasons);
        }
        let read = |key: &str, response: &Value| {
            let read = Declared::read(key, response, |it| {
                it.get("$ref").is_none().then(|| it.clone())
            });
            match place.method == "HEAD" {
                true => read.bare(),
                false => read,
            }
        };
        declared.extend(place.fails.iter().map(|(key, it)| read(key, it)));
        if place.method == "HEAD" {
            for (key, _) in (place.fails.iter()).filter(|(_, it)| it.get("content").is_some()) {
                self.note(format!(
                    "{key} is described with the stated content, and callers never receive it, as an answer to HEAD has no content (RFC 9110 §9.3.2, OA31-119)"
                ));
            }
        }
        for one in declared.iter().filter(|it| it.far) {
            self.note(format!(
                "{} is declared in another document, so no failure is held against it",
                one.key
            ));
        }
        for (status, own) in place.refusals(has_body) {
            let key = status.to_string();
            let Some(stated) = declared.iter().find(|it| it.key == key) else {
                declared.push(read(&key, &own));
                continue;
            };
            let reason = stated.reason(status, |schema, written| {
                let root = serde_json::from_str(&document.value().text());
                root.is_ok_and(|root| holds(&Schemas::new(renamed(root)), schema, written))
            });
            if let Err(why) = &reason {
                self.note(format!(
                    "a request that is refused here cannot be answered with {status} and the reason: {why}. Exposed::refuse is an error then, and Exposed::failure answers in the host's own words"
                ));
            }
            reasons.insert(status, reason);
        }
        // Both can come after the operation has run.
        let late = place.stream.is_some() && place.negotiates();
        if (late || !place.response_headers.is_empty()) && !place.declares(500) {
            self.note(
                "some results cannot be answered after the call has run, and no failure is stated for them. State 500 with Place::fails",
            );
        }
        (declared, reasons)
    }

    /// Where the members go that have no place of their own.
    fn body(
        &mut self,
        place: &Place,
        method: &Method,
        shape: &Shape,
        slots: &mut Vec<Slot>,
    ) -> Body {
        // RFC 9110 gives content no general meaning there, or allows none.
        let section = match *method {
            Method::GET => Some("1"),
            Method::HEAD => Some("2"),
            Method::DELETE => Some("5"),
            Method::OPTIONS => Some("7"),
            _ => None,
        };
        let without = section.is_some() || *method == Method::TRACE;
        let left: Vec<_> = shape
            .members
            .keys()
            .filter(|name| !self.tried.contains(name))
            .cloned()
            .collect();
        // `Place::whole_body` asks for what other methods do by themselves.
        let asked = !self.existing && place.body == Some(Body::Rest);
        let body = match &place.body {
            Some(body) if !asked => body.clone(),
            None if without => {
                for name in &left {
                    self.slot(
                        shape,
                        slots,
                        At::Query,
                        &Entry::new(name, name, Codec::usual(At::Query)),
                    );
                }
                Body::Nothing
            }
            _ if shape.none => Body::Nothing,
            _ if self.tried.is_empty() => Body::Whole,
            _ if left.is_empty() && shape.closed => Body::Nothing,
            _ => Body::Rest,
        };
        if asked && body == Body::Nothing {
            self.no(
                Limit::Mapping,
                "nothing of the input is left for the body that Place::whole_body states",
            );
        }
        if let Body::Member(member) = &body {
            if member == "*" {
                self.no(
                    Limit::Kind,
                    "the body cannot hold the member * alone, as * there means every member without a place of its own. Without Place::body it holds those",
                );
            }
            if self.tried.contains(member) || !shape.members.contains_key(member) {
                self.unnamed(
                    shape,
                    member,
                    format!("{member} is no member that the body can hold alone"),
                );
            }
            self.tried.push(member.clone());
        }
        if let Some(section) = section.filter(|_| body != Body::Nothing) {
            self.note(format!(
                "HTTP gives a body with {method} no general meaning (RFC 9110 §9.3.{section}), and a server or a proxy on the way may refuse the request"
            ));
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
            |name: &&String| !self.tried.contains(name) && !shape.required.contains(*name);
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

    fn statuses(&mut self, place: &Place, has_body: bool, void: bool) {
        let value = |status: &u16| matches!(status, 200..=203 | 207..=299);
        // A value that stands in the header alone needs no content.
        let bare = place.carries == Carries::Nothing && matches!(place.success, 204 | 205);
        if !value(&place.success) && !bare {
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
        if place.success == place.empty && !void {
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
        for (at, (key, _)) in place.fails.iter().enumerate() {
            if place.fails[..at].iter().any(|(it, _)| it == key) {
                self.no(Limit::Mapping, format!("the failure {key} is stated twice"));
            }
            let range = matches!(&**key, "4XX" | "5XX" | "default");
            let status = key.parse::<u16>().is_ok_and(|status| {
                // As OpenAPI writes it, so neither `+404` nor `0404`.
                (400..600).contains(&status) && key.len() == 3 && !place.outcomes.contains(&status)
            });
            // The exact status is read before a range, by OpenAPI and by the kind. So this
            // is allowed, and `Exposed::declares` keeps failures away from that status.
            for status in place.outcomes.iter().filter(|_| range) {
                if covers(key, *status).is_some() {
                    self.note(format!(
                        "{status} comes with a value, so no failure stated by {key} can have it"
                    ));
                }
            }
            if !range && !status {
                self.no(Limit::Mapping, format!("{key} is no failure: a status from 400 to 599, 4XX, 5XX or default, and not one of its values"));
            }
        }
        for (status, _) in place.refusals(has_body) {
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

/// The method that asks with its content (RFC 10008). OpenAPI has a field for it from 3.2 on.
pub(crate) const QUERY: &str = "QUERY";

/// Whether a Path Item of OpenAPI 3.2 has a field for this method. Any other one is a key of
/// `additionalOperations`, in the same letters that are sent (OpenAPI 3.2 §4.9.1).
pub(crate) fn has_field(method: &str) -> bool {
    let method = inspect::Method::from_token(method);
    method.is_ok_and(|it| !matches!(it, inspect::Method::Extension(_)))
}

/// Why no member can be this header field, if none can.
pub(crate) fn unsendable(name: &str) -> Option<(Limit, &'static str)> {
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
        // OpenAPI leaves the effect undefined (OA31-072), and a browser puts every cookie of
        // the site into this one field.
        "cookie" => (
            Limit::Package,
            "it holds every cookie of the site. Place::cookie takes one of them",
        ),
        _ if http::HeaderName::from_bytes(lower.as_bytes()).is_err() => {
            (Limit::Mapping, "that is no name of a field")
        }
        _ => return None,
    })
}

/// The document with its shared schemas also where a stated failure can name them: as the
/// OpenAPI document does. A name that two of them would have there stays unknown.
fn renamed(mut document: Value) -> Value {
    let mut all = BTreeMap::<_, Vec<_>>::new();
    for (name, schema) in document["schemas"].as_object().into_iter().flatten() {
        let name = component(&format!("/schemas/{}", token(name)));
        all.entry(name).or_default().push(schema.clone());
    }
    for (name, mut schemas) in all {
        if let (Some(one), true) = (schemas.pop(), schemas.is_empty()) {
            document["components"]["schemas"][name] = one;
        }
    }
    document
}

/// The schema of what the content of a success holds. The members that are left over beside
/// those in the header have none of their own.
pub(crate) fn output<'d>(
    document: &'d ConformantDocument,
    key: &str,
    carries: &Carries,
) -> Option<JsonRef<'d>> {
    let whole = document
        .value()
        .at(&format!("/operations/{}/output", token(key)))?;
    match carries {
        Carries::Whole => Some(whole),
        Carries::Member(member) => whole.get("properties")?.get(member),
        Carries::Rest | Carries::Nothing => None,
    }
}

/// Why no member of the output can be this response header field, if none can.
fn unreceivable(name: &str, negotiates: bool) -> Option<(Limit, &'static str)> {
    let lower = name.to_ascii_lowercase();
    Some(match &*lower {
        "content-type" => (Limit::OpenApi, "OpenAPI ignores a header of that name"),
        "set-cookie" | "connection" | "keep-alive" | "transfer-encoding" | "te" | "trailer"
        | "upgrade" | "content-length" | "content-encoding" => {
            (Limit::Kind, "callers are not given it (OA31-123)")
        }
        "vary" if negotiates => (
            Limit::Package,
            "it says here that Accept decides the representation",
        ),
        _ if HeaderName::from_bytes(lower.as_bytes()).is_err() => {
            (Limit::Mapping, "that is no name of a field")
        }
        _ => return None,
    })
}

/// Whether a final answer with this status can be a failure, declared or not. OA31-046 and
/// OA31-117 speak of every final answer other than a 2xx, and a 3xx without a `Location` is
/// final (OA31-113). No 1xx is.
pub(crate) fn can_fail(status: u16) -> bool {
    (300..600).contains(&status)
}
