//! A schema of an OBI with every schema it refers to, and where these stand in an OpenAPI
//! document.
use openbindings::{Document, Edit, JsonValue, Reference, ReferenceReport, ReferenceResolution};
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

/// The schema of an OBI that a place belongs to, which is a shared schema or the input or
/// output of an operation, and the rest of the place inside it.
pub(crate) fn home(at: &str) -> Option<(&str, &str)> {
    let depth = match at {
        _ if at.starts_with("/schemas/") => 2,
        _ if at.starts_with("/operations/") => 3,
        _ => return None,
    };
    let mut ends = at.match_indices('/').map(|(end, _)| end);
    let end = ends.nth(depth).unwrap_or(at.len());
    let home = &at[..end];
    let whole = depth == 2 || home.ends_with("/input") || home.ends_with("/output");
    whole.then_some((home, &at[end..]))
}

/// The name that a schema has among the components of an OpenAPI document. OpenAPI allows
/// letters, digits, `.`, `_` and `-` in it. A shared schema keeps a name that fits. In any other
/// name, `_` and two hex digits stand for each byte that is no letter, digit, `.` or `-`, so the
/// old name can be read back.
pub(crate) fn component(home: &str) -> String {
    let name = match home.strip_prefix("/schemas/") {
        Some(token) => untoken(token),
        None => home.trim_start_matches('/').to_owned(),
    };
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-".contains(&byte);
    if name.bytes().all(|byte| plain(byte) || byte == b'_') {
        return name;
    }
    let each = name.bytes().map(|byte| match plain(byte) {
        true => char::from(byte).to_string(),
        false => format!("_{byte:02X}"),
    });
    each.collect()
}

/// Whether a reference means the same in every document.
pub(crate) fn absolute(reference: &str) -> bool {
    let scheme = reference.split_once(':').map(|(scheme, _)| scheme);
    scheme.is_some_and(|scheme| {
        let mut bytes = scheme.bytes();
        bytes.next().is_some_and(|it| it.is_ascii_alphabetic())
            && bytes.all(|it| it.is_ascii_alphanumeric() || b"+-.".contains(&it))
    })
}

/// A JSON Pointer as a URI fragment has it.
pub(crate) fn fragment(pointer: &str) -> String {
    utf8_percent_encode(pointer, FRAGMENT).to_string()
}
/// A reference to a part of a component.
pub(crate) fn reference(home: &str, rest: &str) -> String {
    format!("#/components/schemas/{}{}", component(home), fragment(rest))
}

/// A copy, or nothing where the copy would not be the same.
pub(crate) fn exact(document: &Document, pointer: &str) -> Option<Value> {
    let value = document.value().at(pointer)?.to_owned();
    let copy: Value = serde_json::from_str(&value.text()).ok()?;
    let again = JsonValue::parse(copy.to_string()).ok()?;
    (again.semantic_eq(&value) == Some(true)).then_some(copy)
}

/// One reference in a schema.
pub(crate) struct Lead {
    /// The place of its keyword.
    pub at: String,
    /// The schema of this document that it leads to.
    pub to: Option<String>,
    /// How it is written.
    pub spelling: String,
    /// It stands in a schema with an `$id`, which it may be relative to.
    pub inside: bool,
}
impl Lead {
    /// It names a place in the document around it, so it reads differently in another one.
    pub fn local(&self) -> bool {
        !self.inside && self.spelling.starts_with('#')
    }
}

/// Which schema uses which, as the SDK reads the references of a document.
pub(crate) struct Schemas {
    /// In the order of their places.
    all: Vec<Lead>,
}

impl Schemas {
    pub fn read(document: &Document) -> Result<Self, String> {
        let ReferenceReport::Complete { references } = document.references() else {
            return Err("the document's references cannot all be read".into());
        };
        let mut all = vec![];
        for reference in references {
            let Reference {
                location,
                resource_root,
                spelling,
                resolution,
                ..
            } = reference;
            let Some(at) = location.pointer.as_str().map(str::to_owned) else {
                continue;
            };
            let to = match resolution {
                ReferenceResolution::Located { target, .. } if target.retrieval_uri.is_none() => {
                    target.pointer.as_str().map(str::to_owned)
                }
                _ => None,
            };
            all.push(Lead {
                at,
                to,
                spelling: spelling.unwrap_or_default(),
                inside: resource_root.is_some(),
            });
        }
        all.sort_by(|one, two| one.at.cmp(&two.at));
        Ok(Self { all })
    }
    /// The references at a place or in it.
    pub fn below(&self, pointer: &str) -> impl Iterator<Item = &Lead> {
        let prefix = format!("{pointer}/");
        let first = |place: &str| self.all.partition_point(|lead| *lead.at < *place);
        let own = self.all[first(pointer)..].first();
        let own = own.filter(|lead| lead.at == pointer);
        let inner = self.all[first(&prefix)..].iter();
        own.into_iter()
            .chain(inner.take_while(move |lead| lead.at.starts_with(&prefix)))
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
            for target in self.below(&place).filter_map(|lead| lead.to.as_ref()) {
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
    /// The document with each reference to a place in it as an OpenAPI document writes it. A
    /// reference by an absolute URI or inside a schema with an `$id` stays as it is.
    pub fn moved(&self, document: &Document) -> Result<Document, String> {
        let mut edits = Vec::new();
        for lead in self.all.iter().filter(|lead| lead.local()) {
            // The SDK has already resolved the URI to a JSON Pointer.
            let Some((home, rest)) = lead.to.as_deref().and_then(home) else {
                continue;
            };
            let target = JsonValue::string(&reference(home, rest));
            edits.push(Edit::set_at(
                &*lead.at,
                target.map_err(|why| why.to_string())?,
            ));
        }
        document.edit(&edits).map_err(|why| why.to_string())
    }
}
