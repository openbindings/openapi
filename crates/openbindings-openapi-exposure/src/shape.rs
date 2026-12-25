//! What an operation's input schema says plainly about the members of an object.
use crate::{schemas::token, text::Scalar};
use openbindings::{ConformantDocument, JsonRef};
use std::collections::BTreeMap;

/// One member's type, as far as one text or a list of texts can hold it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Member {
    pub scalar: Scalar,
    pub list: bool,
    /// `null` or an empty list, which a request says by saying nothing.
    pub blank: bool,
    /// `null` inside a list, which is left out of it.
    pub gaps: bool,
}

#[derive(Default)]
pub(crate) struct Shape {
    /// What each named member is, or why no text holds it.
    pub members: BTreeMap<String, Result<Member, String>>,
    pub required: Vec<String>,
    pub object: bool,
    /// No input at all: the schema is `false`.
    pub none: bool,
    /// No member beyond those named.
    pub closed: bool,
    /// Where this package does not look, though members could be named or asked for there.
    pub hidden: Option<String>,
    /// Where the schema stands, once references are followed.
    pub stands_at: Option<String>,
}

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
                scalar,
                list: false,
                blank,
                gaps: false,
            });
        }
        if name != "array" {
            return Err(format!(
                "it is of type {name}, and texts hold a string, a number, a boolean or a list of them"
            ));
        }
        let items = follow(document, format!("{at}/items"))?;
        let items = document.value().at(&items).expect("followed");
        let (scalar, gaps) = one_type(items)
            .and_then(|(name, gaps)| Some((Scalar::named(&name)?, gaps)))
            .ok_or("its items are not all strings, all numbers or all booleans")?;
        let least = schema
            .get("minItems")
            .and_then(|it| it.text().parse::<f64>().ok());
        Ok(Self {
            scalar,
            list: true,
            blank: blank || least.unwrap_or(0.0) < 1.0,
            gaps,
        })
    }
}

impl Shape {
    pub fn read(document: &ConformantDocument, key: &str) -> Self {
        let start = format!("/operations/{}/input", token(key));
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
        let required = schema
            .get("required")
            .and_then(|it| it.elements())
            .into_iter()
            .flatten();
        let mut shape = Self {
            object,
            closed: schema
                .get("additionalProperties")
                .and_then(|it| it.as_bool())
                == Some(false),
            hidden: other_than(schema, &PLAIN).map(|name| format!("the schema uses {name}")),
            required: required
                .filter_map(|it| Some(it.as_str()?.into_owned()))
                .collect(),
            stands_at: Some(at.clone()),
            ..Self::default()
        };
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
        shape
    }
}
