//! The Response Objects that an author states for failures: their schemas join the shared
//! schemas of the document, so that they are read and copied like every other schema.
use super::{Edition, Writer};
use crate::{
    Exposed, Limit, Unfit,
    schemas::{Schemas, absolute, component, fragment, token},
    text::object,
};
use openbindings::{ConformantDocument, Document, Edit, JsonValue};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The objects of OpenAPI that a Response Object can hold.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Response,
    Media,
    Header,
    Encoding,
    Example,
    Link,
    Server,
    Schema,
}
impl Kind {
    /// The fields that OpenAPI 3.2 added.
    fn new_fields(self) -> &'static [&'static str] {
        match self {
            Self::Response => &["summary"],
            Self::Media => &[
                "$ref",
                "description",
                "itemSchema",
                "prefixEncoding",
                "itemEncoding",
            ],
            Self::Header => &["allowReserved"],
            Self::Encoding => &["encoding", "prefixEncoding", "itemEncoding"],
            Self::Example => &["dataValue", "serializedValue"],
            Self::Server => &["name"],
            Self::Link | Self::Schema => &[],
        }
    }
    fn holds(self) -> &'static [(&'static str, Many, Kind)] {
        use Many::{Each, Map, One};
        match self {
            Self::Response => &[
                ("headers", Map, Self::Header),
                ("content", Map, Self::Media),
                ("links", Map, Self::Link),
            ],
            Self::Media => &[
                ("schema", One, Self::Schema),
                ("itemSchema", One, Self::Schema),
                ("examples", Map, Self::Example),
                ("encoding", Map, Self::Encoding),
                ("prefixEncoding", Each, Self::Encoding),
                ("itemEncoding", One, Self::Encoding),
            ],
            Self::Header => &[
                ("schema", One, Self::Schema),
                ("content", Map, Self::Media),
                ("examples", Map, Self::Example),
            ],
            Self::Encoding => &[
                ("headers", Map, Self::Header),
                ("encoding", Map, Self::Encoding),
                ("prefixEncoding", Each, Self::Encoding),
                ("itemEncoding", One, Self::Encoding),
            ],
            Self::Link => &[("server", One, Self::Server)],
            Self::Example | Self::Server | Self::Schema => &[],
        }
    }
}
#[derive(Clone, Copy)]
enum Many {
    One,
    Each,
    Map,
}

/// Every object of a Response Object, the outer one first.
fn walk(kind: Kind, value: &mut Value, visit: &mut dyn FnMut(Kind, &mut Value)) {
    visit(kind, value);
    if kind == Kind::Schema || value.get("$ref").is_some() {
        return;
    }
    for (field, many, inner) in kind.holds() {
        let Some(value) = value.get_mut(*field) else {
            continue;
        };
        match (many, value) {
            (Many::One, value) => walk(*inner, value, visit),
            (Many::Each, Value::Array(all)) => {
                all.iter_mut().for_each(|it| walk(*inner, it, visit));
            }
            (Many::Map, Value::Object(all)) => {
                all.values_mut().for_each(|it| walk(*inner, it, visit));
            }
            _ => {}
        }
    }
}

/// Why an object cannot stand in this description.
fn unfit(kind: Kind, value: &Value, edition: Edition) -> Option<(Limit, String)> {
    if kind == Kind::Schema {
        return None;
    }
    let Value::Object(fields) = value else {
        return Some((Limit::Mapping, format!("has a {kind:?} that is no object")));
    };
    if edition == Edition::V31 {
        let new = kind
            .new_fields()
            .iter()
            .find(|it| fields.contains_key(**it));
        if let Some(field) = new {
            let why = format!("has {field} in a {kind:?}, which only OpenAPI 3.2 has");
            return Some((Limit::OpenApi, why));
        }
        let bare = !fields.contains_key("$ref") && !fields.contains_key("description");
        if kind == Kind::Response && bare {
            let why = "has no description, which OpenAPI 3.1 requires";
            return Some((Limit::OpenApi, why.into()));
        }
    }
    let target = fields.get("$ref")?.as_str().unwrap_or_default();
    (!absolute(target)).then(|| {
        let why = format!(
            "uses {target}, which leads to nothing in the description. Write the {kind:?} out"
        );
        (Limit::Mapping, why)
    })
}

/// The document with every schema of the stated failures among its shared schemas, and
/// where each stands, by its text.
pub(super) fn read(
    document: &ConformantDocument,
    all: &[Exposed],
    edition: Edition,
) -> Result<(Document, BTreeMap<String, String>), Vec<Unfit>> {
    let (mut wrong, mut found) = (vec![], BTreeMap::new());
    for one in all {
        for (status, response) in &one.place.fails {
            let mut no = |limit, why: String| {
                let why = format!("the failure {status} {why}");
                wrong.push(Unfit::new(&one.key, limit, why));
            };
            walk(Kind::Response, &mut response.clone(), &mut |kind, value| {
                if let Some((limit, why)) = unfit(kind, value, edition) {
                    no(limit, why);
                } else if kind == Kind::Schema {
                    let owner = (one.key.clone(), status.clone());
                    found.entry(value.to_string()).or_insert(owner);
                }
            });
        }
    }
    if !wrong.is_empty() {
        return Err(wrong);
    }
    let source = document.document().clone();
    if found.is_empty() {
        return Ok((source, BTreeMap::new()));
    }
    let package = |why: String| vec![Unfit::all(Limit::Package, why)];
    let taken = source.value().get("schemas");
    let mut names = (1..)
        .map(|n| format!("Failure{n}"))
        .filter(|name| taken.is_none_or(|it| it.get(name).is_none()));
    let (mut places, mut owners) = (BTreeMap::new(), BTreeMap::new());
    let mut added = vec![];
    for (text, owner) in found {
        let name = names.next().expect("without an end");
        places.insert(text.clone(), format!("/schemas/{name}"));
        owners.insert(format!("/schemas/{name}"), owner);
        added.push((name, text));
    }
    one_identity(document, &places, &owners)?;
    let parsed = |text: &str| JsonValue::parse(text).map_err(|why| package(why.to_string()));
    let edits = match taken {
        None => vec![Edit::set(&["schemas"], parsed(&object(&added))?)],
        Some(_) => (added.iter())
            .map(|(name, text)| Ok(Edit::set(&["schemas", name], parsed(text)?)))
            .collect::<Result<_, Vec<Unfit>>>()?,
    };
    let source = source
        .edit(&edits)
        .map_err(|why| package(why.to_string()))?;

    // The author may write a shared schema as the OBI does or as the OpenAPI document will.
    let schemas = Schemas::read(&source).map_err(package)?;
    let known = || {
        let all = document.value().get("schemas");
        let all = all.and_then(|it| it.members()).into_iter().flatten();
        all.filter_map(|member| Some(token(&member.name.as_str()?)))
    };
    let mut homes = BTreeMap::<_, Vec<_>>::new();
    for token in known() {
        let name = component(&format!("/schemas/{token}"));
        homes.entry(name).or_default().push(token);
    }
    let mut respelled = vec![];
    let leads = owners
        .iter()
        .flat_map(|(at, owner)| schemas.below(at).map(move |lead| (lead, owner)));
    for (lead, (key, status)) in leads {
        let there = (lead.local() && lead.to.is_none())
            .then(|| lead.spelling.strip_prefix("#/components/schemas/"))
            .flatten()
            .map(|rest| rest.split_at(rest.find('/').unwrap_or(rest.len())));
        let home = there.and_then(|(name, rest)| {
            let name = percent_decode_str(name).decode_utf8().ok()?;
            Some((homes.get(&*name)?, rest))
        });
        if let Some((homes, rest)) = home {
            let [home] = &homes[..] else {
                let why = format!(
                    "the failure {status} uses {}, and several schemas have that name in the OpenAPI document. Name one as #/schemas/<name>",
                    lead.spelling
                );
                wrong.push(Unfit::new(key, Limit::Mapping, why));
                continue;
            };
            let target = JsonValue::string(&format!("#/schemas/{}{rest}", fragment(home)));
            let target = target.map_err(|why| package(why.to_string()))?;
            respelled.push(Edit::set_at(&*lead.at, target));
        }
    }
    if !wrong.is_empty() {
        return Err(wrong);
    }
    let source = source
        .edit(&respelled)
        .map_err(|why| package(why.to_string()))?;
    let schemas = Schemas::read(&source).map_err(package)?;
    for (at, (key, status)) in &owners {
        for lead in schemas.below(at) {
            if lead.to.is_none() && !lead.inside && !absolute(&lead.spelling) {
                let why = format!(
                    "the failure {status} uses {}, which leads to no schema. Name a schema of the document as #/schemas/<name>, or write it out",
                    lead.spelling
                );
                wrong.push(Unfit::new(key, Limit::Mapping, why));
            }
        }
    }
    match wrong.is_empty() {
        true => Ok((source, places)),
        false => Err(wrong),
    }
}

/// Refuses a second schema with the `$id` of another one: a reference by it would have two
/// targets.
fn one_identity(
    document: &ConformantDocument,
    places: &BTreeMap<String, String>,
    owners: &BTreeMap<String, (String, String)>,
) -> Result<(), Vec<Unfit>> {
    fn names(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::Object(all) => {
                let own = all.get("$id").and_then(Value::as_str);
                found.extend(own.filter(|it| absolute(it)).map(str::to_owned));
                all.values().for_each(|it| names(it, found));
            }
            Value::Array(all) => all.iter().for_each(|it| names(it, found)),
            _ => {}
        }
    }
    let read = |text: &str| {
        let mut found = vec![];
        let value = serde_json::from_str(text).map_err(|_| {
            let why = "a schema cannot be read, so no other one can be told apart by its $id";
            vec![Unfit::all(Limit::Package, why)]
        })?;
        names(&value, &mut found);
        Ok::<_, Vec<Unfit>>(found)
    };
    if !places.keys().any(|text| text.contains("$id")) {
        return Ok(());
    }
    let whole = document.value();
    let mut taken = vec![];
    for part in ["schemas", "operations"] {
        if let Some(part) = whole.get(part) {
            taken.extend(read(&part.text())?);
        }
    }
    let mut wrong = vec![];
    for (text, at) in places {
        let own = read(text)?;
        if let Some(name) = own.iter().find(|name| taken.contains(name)) {
            let (key, status) = &owners[at];
            let why = format!(
                "the failure {status} has a schema with the $id {name}, and so has another schema. Refer to that one by it"
            );
            wrong.push(Unfit::new(key, Limit::Mapping, why));
        }
        taken.extend(own);
    }
    match wrong.is_empty() {
        true => Ok(()),
        false => Err(wrong),
    }
}

impl Writer<'_> {
    /// A stated Response Object, with its schemas as the description writes them.
    pub(super) fn failure(&mut self, response: &Value) -> Value {
        let mut response = response.clone();
        walk(Kind::Response, &mut response, &mut |kind, value| {
            if kind == Kind::Schema {
                let at = self.failures.get(&value.to_string()).cloned();
                let at = at.expect("read before");
                *value = self.schema(&at, "a failure").unwrap_or(json!({}));
            }
        });
        response
    }
}
