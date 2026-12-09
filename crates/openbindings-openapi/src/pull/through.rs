//! A target's request and response projected through a binding's member maps: the
//! operation input and output pull would write for a binding whose maps an author wrote, so
//! pull judges that binding as it judges one whose sides it wrote itself.
//!
//! A member map evaluates nothing (OA31-043), so the projection is static. Each input member
//! a slot names takes the schema pull projects for that slot: the parameter's or the body's
//! member schema, or `{"const": <value>}` where pull fills the slot with the one value the
//! parameter's schema admits. A member several slots name takes every such schema, and is
//! required when any of its slots is. A constant slot is the binding's own and gives no
//! member, and so does a slot for an optional parameter no value of which can be sent, which
//! pull's own projection leaves out. The input is a closed object of these members, or, with
//! the rest slot `"*"`, the body's schema beside them.
//!
//! An output member map (OA31-045) gives a closed object: its body member holds the value
//! pull projects the content as, and is required when every documented success response
//! declares content; each header member holds a string, the field's `$headers` value
//! (OA31-123), and is required when every documented success response declares that field
//! required. With `"*"`, the content's schema stands beside the header members.
//!
//! A member whose schema pull cannot judge is left unjudged, with why, and the rest of the
//! side is judged around it ([`rewrite`]): a member whose projected schema leaves part of a
//! source schema out, and a body member pull has no schema for, written as any value.
use super::{J, PAYLOAD_MEMBER, Projection, Why, projected_slot};
use crate::{
    Error, ErrorKind,
    analysis::Profile,
    binding::{OutputMap, Slot},
};
use openbindings::{JsonKind, JsonRef, JsonValue};
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
};

/// A side as pull would write it for a binding: through an author's member map, or the
/// projection's own, whose text it borrows.
pub(super) struct Side<'a> {
    /// Its JSON text.
    pub text: Cow<'a, str>,
    /// Its value, whose references `#/schemas/<key>` resolve in the offered document.
    pub value: JsonValue,
    /// The members whose schema pull cannot judge, each with why.
    pub unjudged: BTreeMap<String, Why>,
    /// Whether a schema it carries leaves part of a source schema out where no member can
    /// be told apart, so nothing can be judged around it.
    pub whole: bool,
}

/// What a report says of a member map this implementation does not project the input
/// through.
const MEDIA: &str = "Pull cannot project a body under the binding's selected media, and its body slot gathers members with \"*\", so it does not judge the operation's input.";
const PART_MEDIA: &str = "The binding's partMedia choices change the body projection. Its body slot gathers members with \"*\", so pull leaves the operation's input unjudged.";
const BODY: &str = "The binding's body slot gathers members with \"*\" into a request body this implementation leaves out of its projection, as it cannot send it under its declared media, so it does not judge the operation's input.";
const SPREAD: &str = "The binding's output places the content's members with \"*\" beside header members, and this implementation cannot establish that the content's schema admits those members and declares none of them, so it does not judge the operation's output.";
const UNCERTAIN: &str = "The binding's output places the content's members with \"*\", and not every documented success response declares content, so this implementation does not judge the operation's output.";
const REST: &str = "The binding's body slot gathers the input's other members with \"*\", beside members other slots name, and this implementation cannot establish that the body's schema admits those members and declares none of them, so it does not judge the operation's input.";

/// Charge `bytes` copied into a side to what remains of the budget for sides,
/// `Options.result_bytes`, so authored maps naming large schemas from many slots cannot
/// copy more than it.
pub(super) fn charge(budget: &Cell<usize>, bytes: usize) -> Result<(), Error> {
    let left = budget.get().checked_sub(bytes).ok_or_else(|| {
        Error::new(
            ErrorKind::Limit,
            "pull-result-limit",
            crate::Remedy::implementation_limit("result_bytes"),
        )
    })?;
    budget.set(left);
    Ok(())
}

/// The members a map gives, in the order a slot first names each, with the distinct schemas
/// of its slots and whether one of them requires it, and those left unjudged.
struct Members<'b> {
    list: Vec<(String, Vec<String>, bool)>,
    unjudged: BTreeMap<String, Why>,
    budget: &'b Cell<usize>,
}
impl Members<'_> {
    /// One slot's member, its schema charged as it is copied, left unjudged when `why` says
    /// so.
    fn add(
        &mut self,
        member: &str,
        schema: &str,
        required: bool,
        why: Option<Why>,
    ) -> Result<(), Error> {
        charge(self.budget, schema.len())?;
        if let Some(why) = why {
            self.unjudged.entry(member.to_owned()).or_insert(why);
        }
        match self.list.iter_mut().find(|(name, ..)| name == member) {
            Some((_, schemas, needed)) => {
                if !schemas.iter().any(|s| s == schema) {
                    schemas.push(schema.to_owned());
                }
                *needed |= required;
            }
            None => self
                .list
                .push((member.to_owned(), vec![schema.to_owned()], required)),
        }
        Ok(())
    }
    fn names(&self) -> BTreeSet<&str> {
        self.list.iter().map(|(name, ..)| name.as_str()).collect()
    }
    /// An object of the members, each under the one schema of its slots or all of them
    /// under `allOf`; closed, it admits no other member.
    fn object(&self, closed: bool) -> J {
        let mut properties = Vec::new();
        let mut required = Vec::new();
        for (name, schemas, needed) in &self.list {
            let schema = match schemas.as_slice() {
                [only] => J::Raw(only.clone()),
                all => J::Obj(vec![(
                    "allOf".into(),
                    J::Arr(all.iter().cloned().map(J::Raw).collect()),
                )]),
            };
            properties.push((name.clone(), schema));
            if *needed {
                required.push(J::Str(name.clone()));
            }
        }
        let mut object = vec![("type".to_owned(), J::Str("object".into()))];
        if !properties.is_empty() || closed {
            object.push(("properties".into(), J::Obj(properties)));
        }
        if !required.is_empty() {
            object.push(("required".into(), J::Arr(required)));
        }
        if closed {
            object.push(("additionalProperties".into(), J::Bool(false)));
        }
        J::Obj(object)
    }
}

/// `schema` and an object of `members` together: the schema alone when there are none and
/// every value it admits is an object, both under `allOf` otherwise. `None` when there are
/// members and the schema may not admit them beside its own, or declares one of them.
fn spread(offered: &JsonValue, schema: JsonRef<'_>, members: &Members<'_>) -> Option<J> {
    let names = members.names();
    if names.is_empty() && object(offered, schema) {
        return Some(J::Raw(schema.text().to_owned()));
    }
    if !names.is_empty() && !open(offered, schema, &names) {
        return None;
    }
    Some(J::Obj(vec![(
        "allOf".into(),
        J::Arr(vec![
            J::Raw(schema.text().to_owned()),
            members.object(false),
        ]),
    )]))
}

/// A side of `written`, parsed for comparison. A spread holds its members under `allOf`,
/// so a member left unjudged there leaves the whole side so.
fn side(
    written: J,
    members: Members<'_>,
    spread: bool,
    lossy: bool,
) -> Result<Side<'static>, Error> {
    let text = written.text();
    // Every schema it copies was charged as it was copied.
    let unbounded = crate::admitted_json_limits();
    let value = JsonValue::parse_with_limits(text.as_bytes(), unbounded).map_err(|_| {
        Error::new(
            ErrorKind::Limit,
            "pull-result-limit",
            crate::Remedy::implementation_limit("result_bytes"),
        )
    })?;
    let whole = lossy || (spread && !members.unjudged.is_empty());
    Ok(Side {
        text: Cow::Owned(text),
        value,
        unjudged: if whole {
            BTreeMap::new()
        } else {
            members.unjudged
        },
        whole,
    })
}

/// The input pull would write for `map`, an author's member map of target `index`, or what
/// a report says when this implementation does not project the input through it. `other` is
/// whether the binding's `media` applies a declared key other than the one pull projects
/// the body under. What the side copies is charged to `budget`.
pub(super) fn input(
    map: JsonRef<'_>,
    projection: &Projection,
    profile: &Profile,
    offered: &JsonValue,
    index: usize,
    body_unjudged: Option<Why>,
    budget: &Cell<usize>,
) -> Result<Result<Side<'static>, &'static str>, Error> {
    let projected = projection.data.get("input");
    let input = offered.at(&format!("/operations/u{index}/input"));
    let schema = |member: &str| input.and_then(|i| i.get("properties")?.get(member));
    let required = |member: &str| {
        input
            .and_then(|i| i.get("required")?.elements())
            .into_iter()
            .flatten()
            .any(|r| r.as_str() == Some(member))
    };
    let lossy = |member: &str| {
        projection
            .lossy_members
            .contains(member)
            .then_some(Why::Lossy)
    };
    let mut members = Members {
        list: Vec::new(),
        unjudged: BTreeMap::new(),
        budget,
    };
    let mut rest = None;
    for entry in map.members().into_iter().flatten() {
        let Some(location) = entry.name.as_str() else {
            continue;
        };
        if location == "body" {
            let Some(slot @ (Slot::Member(_) | Slot::Rest)) = Slot::read(entry.value, true) else {
                continue;
            };
            let body = input
                .and_then(|input| projection.payload_schema(input))
                .filter(|_| body_unjudged.is_none());
            match (slot, body) {
                (Slot::Member(member), Some(body)) => members.add(
                    member,
                    body.text(),
                    required(PAYLOAD_MEMBER),
                    lossy(PAYLOAD_MEMBER),
                )?,
                (Slot::Member(member), None) => {
                    let why = body_unjudged.unwrap_or(Why::Unsent);
                    let required = match why {
                        Why::NonObjectForm { required } => required,
                        _ => profile.body_required,
                    };
                    members.add(member, "{}", required, Some(why))?
                }
                (_, Some(body)) => rest = Some(body),
                (_, None)
                    if matches!(body_unjudged, Some(Why::Media | Why::NonObjectForm { .. })) =>
                {
                    return Ok(Err(MEDIA));
                }
                (_, None) if body_unjudged == Some(Why::PartMedia) => return Ok(Err(PART_MEDIA)),
                (_, None) => return Ok(Err(BODY)),
            }
            continue;
        }
        for slot in entry.value.members().into_iter().flatten() {
            let (Some(name), Some(Slot::Member(member))) =
                (slot.name.as_str(), Slot::read(slot.value, false))
            else {
                continue;
            };
            let compared = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            if profile
                .unsendable
                .keys()
                .any(|(l, n)| *l == location && *n == compared)
            {
                continue;
            }
            match projected_slot(projected, location, name) {
                // Pull's member for the parameter, and its schema.
                Some(written) if written.kind() == JsonKind::String => {
                    let written = written.as_str().unwrap_or_default();
                    let Some(at) = schema(written) else {
                        return Ok(Err(super::NOT_ASSESSED));
                    };
                    members.add(member, at.text(), required(written), lossy(written))?;
                }
                // A required parameter whose schema admits one value: that value.
                Some(constant) => {
                    let Some(value) = constant.get("const") else {
                        return Ok(Err(super::NOT_ASSESSED));
                    };
                    let constant = format!(r#"{{"const":{}}}"#, value.text());
                    members.add(member, &constant, true, None)?;
                }
                // A slot naming no declared parameter makes the map unusable, which pull
                // repairs before it projects.
                None => return Ok(Err(super::NOT_ASSESSED)),
            }
        }
    }
    // The rest slot's body is every member no other slot names, `{}` included, so it is
    // an object whenever the input is one.
    let written = match rest {
        Some(body) => {
            charge(members.budget, body.text().len())?;
            match spread(offered, body, &members) {
                Some(written) => written,
                None => return Ok(Err(REST)),
            }
        }
        None => members.object(true),
    };
    let lossy = rest.is_some() && projection.lossy_members.contains(PAYLOAD_MEMBER);
    side(written, members, rest.is_some(), lossy).map(Ok)
}

/// The output pull would write for `map`, an author's output member map of target `index`,
/// or what a report says when this implementation does not project the output through it.
/// What the side copies is charged to `budget`.
pub(super) fn output(
    map: &OutputMap<'_>,
    projection: &Projection,
    offered: &JsonValue,
    index: usize,
    budget: &Cell<usize>,
) -> Result<Result<Side<'static>, &'static str>, Error> {
    // The value content is read as; none when no success response declares content.
    let read = offered.at(&format!("/operations/u{index}/output"));
    let mut members = Members {
        list: Vec::new(),
        unjudged: BTreeMap::new(),
        budget,
    };
    let mut rest = None;
    let lossy = projection.output_lossy.then_some(Why::Lossy);
    match (map.body, read) {
        (Some(Slot::Member(member)), Some(read)) => {
            members.add(member, read.text(), projection.content, lossy)?
        }
        (Some(Slot::Rest), Some(read)) => rest = Some(read),
        _ => {}
    }
    for (field, member) in &map.header {
        let required = projection.headers.contains(field);
        members.add(member, r#"{"type":"string"}"#, required, None)?;
    }
    let written = match rest {
        // Without content nothing is spread, so the content's schema does not hold.
        Some(_) if !projection.content => return Ok(Err(UNCERTAIN)),
        Some(read) => {
            charge(members.budget, read.text().len())?;
            match spread(offered, read, &members) {
                Some(written) => written,
                None => return Ok(Err(SPREAD)),
            }
        }
        None => members.object(true),
    };
    let whole = rest.is_some() && projection.output_lossy;
    side(written, members, rest.is_some(), whole).map(Ok)
}

/// Reference and applicator keywords through which a schema can describe a member outside
/// its `properties`, so a schema holding one cannot have its members told apart.
const APPLICATORS: [&str; 11] = [
    "$ref",
    "$dynamicRef",
    "allOf",
    "anyOf",
    "oneOf",
    "not",
    "if",
    "then",
    "else",
    "dependentSchemas",
    "unevaluatedProperties",
];

/// `schema` with the schema of each of `members` in its `properties` replaced by what
/// `with` gives for it, as JSON text; one `with` gives nothing for is kept. `None` unless
/// `schema` is an object schema whose members can be told apart: one holding none of
/// [`APPLICATORS`].
pub(super) fn rewrite(
    schema: JsonRef<'_>,
    members: &BTreeSet<&str>,
    with: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let fields = schema.members()?;
    if schema
        .members()?
        .any(|m| m.name.as_str().is_some_and(|n| APPLICATORS.contains(&n)))
    {
        return None;
    }
    let mut out = String::from("{");
    for (index, field) in fields.enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(field.name.text());
        out.push(':');
        let properties = field
            .value
            .members()
            .filter(|_| field.name.as_str() == Some("properties"));
        let Some(properties) = properties else {
            out.push_str(field.value.text());
            continue;
        };
        out.push('{');
        for (index, property) in properties.enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(property.name.text());
            out.push(':');
            let replaced = property
                .name
                .as_str()
                .filter(|name| members.contains(name))
                .and_then(&with);
            out.push_str(replaced.as_deref().unwrap_or(property.value.text()));
        }
        out.push('}');
    }
    out.push('}');
    Some(out)
}

/// The relocated keys a schema refers to, as `#/schemas/<key>`, wherever it holds a
/// schema; values it carries as data (`const`, `enum`, `default`, examples) are not read.
pub(super) fn refs(
    schema: JsonRef<'_>,
    relocated: &std::collections::BTreeMap<String, crate::projection::Relocated>,
) -> BTreeSet<String> {
    const DATA: [&str; 5] = ["const", "enum", "default", "examples", "example"];
    let mut keys = BTreeSet::new();
    let mut pending = vec![schema];
    while let Some(node) = pending.pop() {
        match node.kind() {
            JsonKind::Object => {
                for member in node.members().into_iter().flatten() {
                    let name = member.name.as_str().unwrap_or_default();
                    if name == "$ref"
                        && let Some(key) = member
                            .value
                            .as_str()
                            .and_then(|r| r.strip_prefix("#/schemas/"))
                            .filter(|key| relocated.contains_key(*key))
                    {
                        keys.insert(key.to_owned());
                    } else if !DATA.contains(&name) {
                        pending.push(member.value);
                    }
                }
            }
            JsonKind::Array => pending.extend(node.elements().into_iter().flatten()),
            _ => {}
        }
    }
    keys
}

/// Keywords that describe a schema without constraining a value.
const ANNOTATIONS: [&str; 9] = [
    "title",
    "description",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "$comment",
    "format",
];
pub(super) fn annotation(name: &str) -> bool {
    ANNOTATIONS.contains(&name) || name.starts_with("x-")
}
/// The schema a reference `#/schemas/<key>` names in the offered document.
fn followed<'v>(offered: &'v JsonValue, reference: JsonRef<'_>) -> Option<JsonRef<'v>> {
    let key = reference.as_str()?.strip_prefix("#/schemas/")?;
    offered.at(&format!("/schemas/{key}"))
}

/// Whether every value `schema` admits is an object: it, or the schema a chain of plain
/// references from it ends at, declares `"type": "object"`.
fn object(offered: &JsonValue, schema: JsonRef<'_>) -> bool {
    let mut schema = Some(schema);
    for _ in 0..32 {
        let Some(at) = schema else {
            return false;
        };
        if at.get("type").and_then(|t| t.as_str()) == Some("object") {
            return true;
        }
        let plain = at.members().into_iter().flatten().all(|m| {
            m.name
                .as_str()
                .is_some_and(|name| name == "$ref" || annotation(name))
        });
        schema = at
            .get("$ref")
            .filter(|_| plain)
            .and_then(|r| followed(offered, r));
    }
    false
}

/// Whether `schema` provably admits an object holding members named in `names` beside the
/// ones it describes, and describes none of them: through its references and `allOf`, it
/// carries only `type`, `properties` and `required` naming none of them, an
/// `additionalProperties` admitting anything, and annotations. Anything else could constrain
/// the extra members, so the answer is no.
fn open(offered: &JsonValue, schema: JsonRef<'_>, names: &BTreeSet<&str>) -> bool {
    let mut pending = vec![schema];
    let mut steps = 0;
    while let Some(at) = pending.pop() {
        steps += 1;
        if steps > 64 {
            return false;
        }
        if at.as_bool() == Some(true) {
            continue;
        }
        let Some(members) = at.members() else {
            return false;
        };
        for member in members {
            let name = member.name.as_str().unwrap_or_default();
            let value = member.value;
            let admits = match name {
                "type" => true,
                "$ref" => match followed(offered, value) {
                    Some(target) => {
                        pending.push(target);
                        true
                    }
                    None => false,
                },
                "allOf" => match value.elements() {
                    Some(branches) => {
                        pending.extend(branches);
                        true
                    }
                    None => false,
                },
                "properties" => value.members().is_some_and(|mut m| {
                    m.all(|p| !p.name.as_str().is_some_and(|n| names.contains(n)))
                }),
                "required" => value
                    .elements()
                    .is_some_and(|mut e| e.all(|r| !r.as_str().is_some_and(|n| names.contains(n)))),
                "additionalProperties" => {
                    value.as_bool() == Some(true) || value.members().is_some_and(|m| m.len() == 0)
                }
                _ => annotation(name),
            };
            if !admits {
                return false;
            }
        }
    }
    true
}
