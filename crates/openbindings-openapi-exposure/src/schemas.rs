//! A schema of an OBI with every shared schema it refers to. Nothing here knows
//! any binding kind.
use openbindings::{
    ConformantDocument, Document, Edit, JsonValue, Reference, ReferenceReport, ReferenceResolution,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use std::collections::BTreeSet;

// Leave pointer separators, escapes and common schema keywords readable.
// In particular, a literal percent in a token must survive URI decoding.
const FRAGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'~')
    .remove(b'$')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_');

pub(crate) fn token(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}
pub(crate) fn untoken(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// Whether a place is this one or lies in it.
fn within(place: &str, outer: &str) -> bool {
    let rest = place.strip_prefix(outer);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A copy, or nothing where the copy would not be the same.
pub(crate) fn exact(document: &Document, pointer: &str) -> Option<Value> {
    let value = document.value().at(pointer)?.to_owned();
    let copy: Value = serde_json::from_str(&value.text()).ok()?;
    let again = JsonValue::parse(copy.to_string()).ok()?;
    (again.semantic_eq(&value) == Some(true)).then_some(copy)
}

/// Which schema uses which, as the SDK reads the references of a document.
pub(crate) struct Schemas {
    /// The place of each reference, and what it leads to: a pointer, or why none will do.
    all: Vec<(String, Result<String, String>)>,
    /// Places that have an identifier of their own.
    named: Vec<String>,
}

impl Schemas {
    pub fn read(document: &ConformantDocument) -> Result<Self, String> {
        let ReferenceReport::Complete { references } = document.document().references() else {
            return Err("the document's references cannot all be read".into());
        };
        let (mut all, mut named) = (vec![], vec![]);
        for reference in references {
            let Reference {
                location,
                resource_root,
                keyword,
                spelling,
                resolution,
                ..
            } = reference;
            let Some(place) = location.pointer.as_str().map(str::to_owned) else {
                continue;
            };
            named.extend(resource_root.and_then(|root| root.pointer.as_str().map(str::to_owned)));
            let spelling = spelling.unwrap_or_default();
            let leads = match resolution {
                ReferenceResolution::Located {
                    target,
                    dynamic_lookup: false,
                } if keyword == "$ref" && target.retrieval_uri.is_none() => {
                    target.pointer.as_str().map(str::to_owned).ok_or(spelling)
                }
                _ => Err(spelling),
            };
            all.push((place, leads));
        }
        all.sort();
        Ok(Self { all, named })
    }
    fn below(&self, pointer: &str) -> impl Iterator<Item = &Result<String, String>> {
        let prefix = format!("{pointer}/");
        let start = self.all.partition_point(|(place, _)| *place < prefix);
        (self.all[start..].iter())
            .take_while(move |(place, _)| place.starts_with(&prefix))
            .map(|(_, leads)| leads)
    }
    /// The shared schemas that these places lead to, by their token in a pointer, and
    /// every other place in the document that they lead to.
    pub fn needs(
        &self,
        places: impl IntoIterator<Item = String>,
    ) -> (BTreeSet<String>, Vec<String>) {
        let (mut found, mut elsewhere) = (BTreeSet::new(), vec![]);
        let mut ahead: Vec<_> = places.into_iter().collect();
        while let Some(place) = ahead.pop() {
            for target in self.below(&place).flatten() {
                let Some(name) = target.strip_prefix("/schemas/") else {
                    elsewhere.push(target.clone());
                    continue;
                };
                let name = name.split('/').next().unwrap_or_default();
                if found.insert(name.to_owned()) {
                    ahead.push(format!("/schemas/{name}"));
                }
            }
        }
        (found, elsewhere)
    }
    /// The shared schemas that a copy needs beside it, or why a copy would not mean the same.
    pub fn portable(&self, pointer: &str) -> Result<BTreeSet<String>, String> {
        let (used, elsewhere) = self.needs([pointer.to_owned()]);
        if let Some(target) = elsewhere.first() {
            return Err(format!("it uses {target}"));
        }
        let places = used.iter().map(|name| format!("/schemas/{name}"));
        for place in places.chain([pointer.to_owned()]) {
            let own = |root: &String| within(root, &place) || within(&place, root);
            if self.named.iter().any(own) {
                return Err("a schema has an $id of its own".into());
            }
            if let Some(Err(spelling)) = self.below(&place).find(|leads| leads.is_err()) {
                return Err(format!("it uses {spelling}"));
            }
        }
        Ok(used)
    }
    /// The document with each reference to a shared schema spelled for another home.
    pub fn moved(&self, document: &Document, home: &str) -> Result<Document, String> {
        let mut edits = Vec::new();
        for (place, leads) in &self.all {
            let Ok(target) = leads else { continue };
            let Some(target) = target.strip_prefix("/schemas/") else {
                continue;
            };
            // The SDK has already resolved the URI to a JSON Pointer.
            let target = utf8_percent_encode(target, FRAGMENT);
            let target = JsonValue::string(&format!("{home}{target}"));
            edits.push(Edit::set_at(
                &**place,
                target.map_err(|why| why.to_string())?,
            ));
        }
        document.edit(&edits).map_err(|why| why.to_string())
    }
}
