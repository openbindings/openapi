//! What an operation's input schema says plainly about the members of an object.
use crate::{
    schemas::token,
    split::{required, unseen},
    text::{Keys, Scalar, Texts},
};
use openbindings::{ConformantDocument, JsonRef};
use std::collections::{BTreeMap, BTreeSet};

/// One member's type, as far as one text or a list of texts can hold it.
#[derive(Clone, Debug)]
pub(crate) struct Member {
    pub value: Texts,
    /// `null` or an empty list, which a request says by saying nothing.
    pub blank: bool,
    /// `null` inside a list, which is left out of it.
    pub gaps: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Shape {
    /// What each named member is, or why no text holds it.
    pub members: BTreeMap<String, Result<Member, String>>,
    pub required: BTreeSet<String>,
    pub object: bool,
    /// No input at all: the schema is `false`.
    pub none: bool,
    /// No member beyond those named.
    pub closed: bool,
    /// Where this package does not look, though members could be named or asked for there.
    pub hidden: Option<String>,
    /// Where the schema stands, once references are followed.
    pub stands_at: Option<String>,
    /// Whether every request says something, so that none stands for a call without input.
    pub asks: bool,
    /// Members that an existing binding puts into the request, and that the input does not
    /// have: a constant, or the second place of a member.
    pub made: Vec<String>,
    /// The input is the native request of an existing binding, and these members are those of
    /// its parts.
    pub native: bool,
}

const ITEMS: &str = "its items are not all strings, all numbers or all booleans";

/// Annotations, which ask for nothing.
const SAYS_NOTHING: [&str; 9] = [
    "title",
    "description",
    "examples",
    "default",
    "deprecated",
    "$comment",
    "$schema",
    "readOnly",
    "writeOnly",
];
/// What says something of an object that texts can hold.
const PLAIN: [&str; 6] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "minProperties",
    "maxProperties",
];

/// Follows `$ref` where it is a pointer into this document and nothing beside it says
/// more. Anything else is not guessed at.
fn follow(document: &ConformantDocument, mut at: String) -> Result<String, String> {
    for _ in 0..32 {
        let schema = document
            .value()
            .at(&at)
            .ok_or("a reference leads nowhere")?;
        if schema.get("$id").is_some() {
            return Err("a schema has an $id of its own".into());
        }
        let Some(target) = schema.get("$ref") else {
            return Ok(at);
        };
        if let Some(name) = other_than(schema, &["$ref"]) {
            return Err(format!("a schema says {name} beside its $ref"));
        }
        let target = target.as_str().unwrap_or_default().into_owned();
        at = match target.strip_prefix('#') {
            Some(pointer) if pointer.starts_with('/') && !pointer.contains('%') => pointer.into(),
            _ => return Err(format!("{target} is not in this document")),
        };
    }
    Err("references go in a circle".into())
}

/// The names of everything a schema says.
pub(crate) fn keywords(schema: JsonRef<'_>) -> impl Iterator<Item = String> {
    let all = schema.members().into_iter().flatten();
    all.filter_map(|member| Some(member.name.as_str()?.into_owned()))
}

/// A keyword that says something, and is none of these.
fn other_than(schema: JsonRef<'_>, known: &[&str]) -> Option<String> {
    keywords(schema).find(|name| !known.contains(&&**name) && !SAYS_NOTHING.contains(&&**name))
}

/// The one type a schema states beside `null`, and whether it allows `null`.
fn one_type(schema: JsonRef<'_>) -> Option<(String, bool)> {
    let kind = schema.get("type")?;
    if let Some(name) = kind.as_str() {
        return Some((name.into_owned(), false));
    }
    let names: Vec<_> = kind
        .elements()?
        .filter_map(|it| Some(it.as_str()?.into_owned()))
        .collect();
    let mut other = names.iter().filter(|name| *name != "null");
    match (other.next(), other.next()) {
        (Some(one), None) => Some((one.clone(), names.len() > 1)),
        _ => None,
    }
}

impl Member {
    fn read(document: &ConformantDocument, at: String) -> Result<Self, String> {
        let at = follow(document, at)?;
        let schema = document.value().at(&at).expect("followed");
        let (name, blank) = one_type(schema).ok_or("its schema does not state one type")?;
        if let Some(scalar) = Scalar::named(&name) {
            return Ok(Self {
                value: Texts::One(scalar),
                blank,
                gaps: false,
            });
        }
        if name == "object" {
            return Self::object(document, &at, blank);
        }
        if name != "array" {
            return Err(format!(
                "it is of type {name}, and texts hold a string, a number, a boolean or a list of them"
            ));
        }
        // `items` says nothing of the places that `prefixItems` speaks of.
        let first = schema.get("prefixItems").and_then(JsonRef::len);
        let first = (0..first.unwrap_or(0)).map(|place| format!("{at}/prefixItems/{place}"));
        let (mut all, mut gaps) = (None::<Scalar>, false);
        for place in first.chain([format!("{at}/items")]) {
            let place = follow(document, place)?;
            let (name, null) = document
                .value()
                .at(&place)
                .and_then(one_type)
                .ok_or(ITEMS)?;
            let one = Scalar::named(&name).ok_or(ITEMS)?;
            all = Some(all.map_or(Some(one), |all| one.with(all)).ok_or(ITEMS)?);
            gaps |= null;
        }
        let scalar = all.expect("`items` at least");
        let least = schema
            .get("minItems")
            .and_then(|it| it.text().parse::<f64>().ok());
        Ok(Self {
            value: Texts::List(scalar),
            blank: blank || least.unwrap_or(0.0) < 1.0,
            gaps,
        })
    }
}

impl Member {
    /// An object whose every named member one text can hold.
    fn object(document: &ConformantDocument, at: &str, blank: bool) -> Result<Self, String> {
        let schema = document.value().at(at).expect("followed");
        if let Some(name) = other_than(schema, &PLAIN) {
            return Err(format!("it is of type object, and its schema uses {name}"));
        }
        let mut gaps = false;
        let mut scalar = |place: String| {
            let place = follow(document, place)?;
            let schema = document.value().at(&place).expect("followed");
            let (name, null) = one_type(schema).ok_or("a member does not state one type")?;
            gaps |= null;
            Scalar::named(&name).ok_or(format!("a member is of type {name}"))
        };
        let mut keys = Keys::default();
        let properties = schema.get("properties").and_then(|it| it.members());
        for member in properties.into_iter().flatten() {
            let name = member.name.as_str().ok_or("a member's name is no text")?;
            let read = scalar(format!("{at}/properties/{}", token(&name)));
            let read = read.map_err(|why| {
                format!("it is of type object, and {why}, where texts hold a string, a number or a boolean")
            })?;
            keys.fields.insert(name.into_owned(), read);
        }
        match schema.get("additionalProperties") {
            Some(others) if others.as_bool() == Some(false) => keys.closed = true,
            Some(others) if others.as_bool().is_none() => {
                keys.others = scalar(format!("{at}/additionalProperties")).ok();
            }
            _ => {}
        }
        if keys.fields.is_empty() && keys.others.is_none() {
            return Err(
                "it is of type object, and its schema names no member that a text can hold".into(),
            );
        }
        let least = schema
            .get("minProperties")
            .and_then(|it| it.as_number()?.to_u64());
        let required = schema.get("required").and_then(|it| it.len());
        Ok(Self {
            value: Texts::Object(keys),
            blank: blank || (least.unwrap_or(0) == 0 && required.unwrap_or(0) == 0),
            gaps,
        })
    }
}

impl Shape {
    /// The input of an operation.
    pub fn read(document: &ConformantDocument, key: &str) -> Self {
        Self::at(document, format!("/operations/{}/input", token(key)))
    }
    /// The schema at a place in the document, which need not be there.
    pub fn at(document: &ConformantDocument, start: String) -> Self {
        let Some(input) = document.value().at(&start) else {
            return Self::default();
        };
        if input.as_bool() == Some(false) {
            return Self {
                closed: true,
                none: true,
                ..Self::default()
            };
        }
        let at = match follow(document, start) {
            Ok(at) => at,
            Err(why) => {
                return Self {
                    hidden: Some(why),
                    ..Self::default()
                };
            }
        };
        let schema = document.value().at(&at).expect("followed");
        let object = schema
            .get("type")
            .is_some_and(|it| it.as_str().as_deref() == Some("object"));
        let mut shape = Self {
            object,
            closed: schema
                .get("additionalProperties")
                .and_then(|it| it.as_bool())
                == Some(false)
                && schema.get("patternProperties").is_none(),
            required: required(document, &at),
            stands_at: Some(at.clone()),
            ..Self::default()
        };
        shape.asks = !shape.required.is_empty();
        for member in schema
            .get("properties")
            .and_then(|it| it.members())
            .into_iter()
            .flatten()
        {
            let Some(name) = member.name.as_str() else {
                continue;
            };
            let read = Member::read(document, format!("{at}/properties/{}", token(&name)));
            shape.members.insert(name.into_owned(), read);
        }
        let known = |name: &str| shape.members.contains_key(name);
        shape.hidden = keywords(schema)
            .filter(|name| !matches!(&**name, "properties" | "required"))
            .find(|name| unseen(document, &at, name, &known))
            .map(|name| format!("the schema uses {name}"));
        shape
    }
}
