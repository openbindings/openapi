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
//! the rest slot `"*"`, the body's schema beside them. A `filename` slot's member is a string,
//! or a list of them for an array of files (OA31-136).
//!
//! An output member map (OA31-045) gives a closed object: its body member holds the value
//! pull projects the content as, and is required when every documented success response
//! declares content; each header member holds a string, the field's `$headers` value
//! (OA31-123), and is required when every documented success response declares that field
//! required. With `"*"`, the content's schema stands beside the header members.
//!
//! A member whose schema pull cannot judge is left unjudged, with why, and the rest of the
//! side is judged around it ([`rewrite`]): a member whose projected schema holds one that
//! could not be read, and a body member pull has no schema for, written as any value.
use super::{J, PAYLOAD_MEMBER, Projection, Why, projected_slot};
use crate::{
    Error,
    analysis::Profile,
    binding::{FILE_NAMES, FORM_DATA, OutputMap, PART_HEADERS, Slot, rest_form},
};
use openbindings::{JsonKind, JsonRef, JsonValue};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
};

/// A side as pull would write it for a binding: through an author's member map, or the
/// projection's own.
pub(super) struct Side {
    /// Its value, whose references `#/schemas/<key>` resolve in the offered document.
    pub value: JsonValue,
    /// The target pull generated it for, when no author's map did.
    pub generated: Option<usize>,
    /// The members whose schema pull cannot judge, each with why.
    pub unjudged: BTreeMap<String, Why>,
    /// Whether it holds a schema that could not be read where no member can be told apart,
    /// so nothing can be judged around it.
    pub whole: bool,
}
impl Side {
    /// Whether pull has no schema for a member, which is then never judged, even where it
    /// compares equal.
    pub fn unseen(&self) -> bool {
        self.unjudged.values().any(|why| *why != Why::Unread)
    }
}

/// What a report says of a member map this implementation does not project the input
/// through.
const MEDIA: &str = "Pull leaves the operation's input unjudged, because it cannot project the body that the binding's body slot gathers.";
const PART_MEDIA: &str = "Pull leaves the operation's input unjudged, because the binding's partMedia changes the body its body slot gathers.";
const BODY: &str = "Pull leaves the operation's input unjudged, because it cannot send the body that the binding's body slot gathers.";
const SPREAD: &str = "Pull leaves the operation's output unjudged, because it cannot tell how the content's schema treats the header members of the binding's output.";
const UNCERTAIN: &str = "Pull leaves the operation's output unjudged, because the binding's output spreads the content and not every success response declares any.";
const FORM_REST: &str = "Pull leaves the operation's input unjudged, because the binding's formData slot \"*\" gives the form every member no other slot names.";
const REST: &str = "Pull leaves the operation's input unjudged, because it cannot tell how the body's schema treats the members that other slots name.";

/// Charge `bytes` copied into a side to what remains of the budget for sides,
/// `Options.result_bytes`, so authored maps naming large schemas from many slots cannot
/// copy more than it.
pub(super) fn charge(budget: &Cell<usize>, bytes: usize) -> Result<(), Error> {
    let left = budget.get().checked_sub(bytes).ok_or_else(over_limit)?;
    budget.set(left);
    Ok(())
}

pub(super) fn over_limit() -> Error {
    Error::over_results("pull-result-limit")
}

/// The value of a schema pull writes, whose copies were charged as they were made.
pub(super) fn parsed(text: String) -> Result<JsonValue, Error> {
    JsonValue::parse_with_limits(text, crate::admitted_json_limits()).map_err(|_| over_limit())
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
        return Some(J::Raw(schema.text().into_owned()));
    }
    if !names.is_empty() && !open(offered, schema, &names) {
        return None;
    }
    Some(J::Obj(vec![(
        "allOf".into(),
        J::Arr(vec![
            J::Raw(schema.text().into_owned()),
            members.object(false),
        ]),
    )]))
}

/// A side of `written`, parsed for comparison. A spread holds its members under `allOf`,
/// so a member left unjudged there leaves the whole side so.
fn side(written: J, members: Members<'_>, spread: bool, unread: bool) -> Result<Side, Error> {
    let whole = unread || (spread && !members.unjudged.is_empty());
    Ok(Side {
        value: parsed(written.text())?,
        generated: None,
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
) -> Result<Result<Side, &'static str>, Error> {
    let projected = projection.data.get("input");
    let input = offered.at(&format!("/operations/u{index}/input"));
    let schema = |member: &str| input.and_then(|i| i.get("properties")?.get(member));
    let required = |member: &str| {
        input
            .and_then(|i| i.get("required")?.elements())
            .into_iter()
            .flatten()
            .any(|r| r.as_str().as_deref() == Some(member))
    };
    let unread = |member: &str| {
        projection
            .unread_members
            .contains(member)
            .then_some(Why::Unread)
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
                    &member,
                    &body.text(),
                    required(PAYLOAD_MEMBER),
                    unread(PAYLOAD_MEMBER),
                )?,
                (Slot::Member(member), None) => {
                    let why = body_unjudged.unwrap_or(Why::Unsent);
                    let required = match why {
                        Why::NonObjectForm { required } => required,
                        _ => profile.body_required,
                    };
                    members.add(&member, "{}", required, Some(why))?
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
        if location == FORM_DATA && rest_form(entry.value) {
            return Ok(Err(FORM_REST));
        }
        for slot in entry.value.members().into_iter().flatten() {
            let (Some(name), Some(Slot::Member(member))) =
                (slot.name.as_str(), Slot::read(slot.value, false))
            else {
                continue;
            };
            // A file's name is a string, and an array member takes one or `null` per item.
            if location == FILE_NAMES {
                let array = input
                    .and_then(|input| projection.payload_schema(input))
                    .and_then(|body| body.get("properties")?.get(&name)?.get("type"))
                    .is_some_and(|ty| array_type(ty));
                let schema = if array {
                    r#"{"type":"array","items":{"type":["string","null"]}}"#
                } else {
                    r#"{"type":"string"}"#
                };
                members.add(&member, schema, false, None)?;
                continue;
            }
            // The headers of one part, by name.
            if location == PART_HEADERS {
                members.add(&member, r#"{"type":"object"}"#, false, None)?;
                continue;
            }
            let compared = if location == "header" {
                name.to_ascii_lowercase()
            } else {
                (*name).to_owned()
            };
            // Pull leaves a `Content-Type` parameter to the body, and its slot to the author.
            let typed = profile.content_type.is_some()
                && location == "header"
                && compared == crate::content_type::FIELD
                && projected_slot(projected, &location, &name).is_none();
            if typed
                || profile
                    .unsendable
                    .keys()
                    .any(|(l, n)| *l == location && *n == compared)
            {
                continue;
            }
            match projected_slot(projected, &location, &name) {
                // Pull's member for the parameter, and its schema.
                Some(written) if written.kind() == JsonKind::String => {
                    let written = written.as_str().unwrap_or_default();
                    let Some(at) = schema(&written) else {
                        return Ok(Err(super::NOT_ASSESSED));
                    };
                    members.add(&member, &at.text(), required(&written), unread(&written))?;
                }
                // A required parameter whose schema admits one value: that value.
                Some(constant) => {
                    let Some(value) = constant.get("const") else {
                        return Ok(Err(super::NOT_ASSESSED));
                    };
                    let constant = format!(r#"{{"const":{}}}"#, value.text());
                    members.add(&member, &constant, true, None)?;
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
    let unread = rest.is_some() && projection.unread_members.contains(PAYLOAD_MEMBER);
    side(written, members, rest.is_some(), unread).map(Ok)
}

/// Whether a schema's `type` is an array, or an array beside `null`.
fn array_type(ty: JsonRef<'_>) -> bool {
    let array = |ty: JsonRef<'_>| ty.as_str().as_deref() == Some("array");
    array(ty) || ty.elements().is_some_and(|mut types| types.any(array))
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
) -> Result<Result<Side, &'static str>, Error> {
    // The value content is read as; none when no success response declares content.
    let read = offered.at(&format!("/operations/u{index}/output"));
    let mut members = Members {
        list: Vec::new(),
        unjudged: BTreeMap::new(),
        budget,
    };
    let mut rest = None;
    let unread = projection.output_unread.then_some(Why::Unread);
    match (&map.body, read) {
        (Some(Slot::Member(member)), Some(read)) => {
            members.add(member, &read.text(), projection.content, unread)?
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
    let whole = rest.is_some() && projection.output_unread;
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
        .any(|m| m.name.as_str().is_some_and(|n| APPLICATORS.contains(&&*n)))
    {
        return None;
    }
    let mut out = String::from("{");
    for (index, field) in fields.enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&field.name.text());
        out.push(':');
        let properties = field
            .value
            .members()
            .filter(|_| field.name.as_str().as_deref() == Some("properties"));
        let Some(properties) = properties else {
            out.push_str(&field.value.text());
            continue;
        };
        out.push('{');
        for (index, property) in properties.enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&property.name.text());
            out.push(':');
            let replaced = property
                .name
                .as_str()
                .filter(|name| members.contains(&**name))
                .and_then(|name| with(&name));
            match replaced {
                Some(replaced) => out.push_str(&replaced),
                None => out.push_str(&property.value.text()),
            }
        }
        out.push('}');
    }
    out.push('}');
    Some(out)
}

/// Whether `schema`, the input an operation declares, can hold an object and says more of it
/// than `"type": "object"`, `properties`, `required`, `additionalProperties` and annotations
/// do. What it says of one member then cannot be told from what it says of the others.
pub(super) fn unsplit(schema: JsonRef<'_>) -> bool {
    let object = |kind: JsonRef<'_>| kind.as_str().as_deref() == Some("object");
    match schema.get("type") {
        Some(kind) if object(kind) => schema.members().into_iter().flatten().any(|field| {
            let name = field.name.as_str();
            !name.is_some_and(|name| STRUCTURE.contains(&&*name) || annotation(&name))
        }),
        Some(kind) => kind.elements().into_iter().flatten().any(object),
        None => schema.text() != "false",
    }
}
/// The keywords of an object schema whose members can be told apart.
const STRUCTURE: [&str; 4] = ["type", "properties", "required", "additionalProperties"];

/// `schema`, the input an operation declares, as a map taking `taken` is judged against it
/// (OA31-044): a closed object of the members the map takes. With it, the names of those it
/// ignores. `None` when that is `schema` itself, or when `schema` is [`unsplit`] or holds no
/// object.
pub(super) fn only(
    schema: JsonRef<'_>,
    taken: &BTreeSet<String>,
) -> Option<(String, BTreeSet<String>)> {
    if unsplit(schema) || schema.get("type")?.as_str()? != "object" {
        return None;
    }
    let declared = schema.get("properties").and_then(|p| p.members());
    let required = schema.get("required").and_then(|r| r.elements());
    let ignored: BTreeSet<String> = (declared.into_iter().flatten())
        .filter_map(|property| property.name.as_str())
        .chain((required.into_iter().flatten()).filter_map(|name| name.as_str()))
        .filter(|name| !taken.contains(&**name))
        .map(|name| name.into_owned())
        .collect();
    let open = schema.get("additionalProperties");
    let closed = open.is_some_and(|open| open.text() == "false");
    let noted = (schema.members()?).any(|m| m.name.as_str().is_some_and(|n| annotation(&n)));
    if ignored.is_empty() && closed && !noted {
        return None;
    }
    let (properties, required) = members_where(schema, |name| !ignored.contains(name));
    let mut own = vec![
        ("type".to_owned(), J::Str("object".into())),
        ("properties".into(), J::Obj(properties)),
    ];
    if !required.is_empty() {
        own.push(("required".into(), J::Arr(required)));
    }
    own.push(("additionalProperties".into(), J::Bool(false)));
    Some((J::Obj(own).text(), ignored))
}

/// `value`, an input pull proposes for what [`only`] left of `held`, with the rest of `held`:
/// the members the map ignores, its annotations and whether it admits others. A proposal
/// takes none of it from the operation.
pub(super) fn beside(value: JsonRef<'_>, held: JsonRef<'_>, ignored: &BTreeSet<String>) -> String {
    let mut own = members_where(value, |_| true);
    let kept = members_where(held, |name| ignored.contains(name));
    own.0.extend(kept.0);
    own.1.extend(kept.1);
    with_members(held, own)
}

/// The declared and the required members of an object schema.
type Declared = (Vec<(String, J)>, Vec<J>);

/// Those of `schema` whose names `keep` keeps.
fn members_where(schema: JsonRef<'_>, keep: impl Fn(&str) -> bool) -> Declared {
    let properties = schema.get("properties").and_then(|p| p.members());
    let required = schema.get("required").and_then(|r| r.elements());
    (
        (properties.into_iter().flatten())
            .filter_map(|property| Some((property.name.as_str()?, property.value)))
            .filter(|(name, _)| keep(name))
            .map(|(name, value)| (name.into_owned(), J::Raw(value.text().into_owned())))
            .collect(),
        (required.into_iter().flatten())
            .filter_map(|name| name.as_str())
            .filter(|name| keep(name))
            .map(|name| J::Str(name.into_owned()))
            .collect(),
    )
}

/// The object schema `schema` with these members in place of its own.
fn with_members(schema: JsonRef<'_>, (properties, required): Declared) -> String {
    let mut out: Vec<(String, J)> = (schema.members().into_iter().flatten())
        .filter_map(|field| Some((field.name.as_str()?, field.value)))
        .filter(|(name, _)| !matches!(&**name, "properties" | "required"))
        .map(|(name, value)| (name.into_owned(), J::Raw(value.text().into_owned())))
        .collect();
    out.push(("properties".into(), J::Obj(properties)));
    if !required.is_empty() {
        out.push(("required".into(), J::Arr(required)));
    }
    J::Obj(out).text()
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
    let key = super::renames::spelled_key(reference.as_str()?)?;
    offered.get("schemas")?.get(key.as_ref())
}

/// Whether every value `schema` admits is an object: it, or the schema a chain of plain
/// references from it ends at, declares `"type": "object"`.
fn object(offered: &JsonValue, schema: JsonRef<'_>) -> bool {
    let mut schema = Some(schema);
    for _ in 0..32 {
        let Some(at) = schema else {
            return false;
        };
        if at.get("type").and_then(|t| t.as_str()).as_deref() == Some("object") {
            return true;
        }
        let plain = at.members().into_iter().flatten().all(|m| {
            m.name
                .as_str()
                .is_some_and(|name| name == "$ref" || annotation(&name))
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
            let name = member.name.as_str();
            let name = name.as_deref().unwrap_or_default();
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
                    m.all(|p| !p.name.as_str().is_some_and(|n| names.contains(&*n)))
                }),
                "required" => value.elements().is_some_and(|mut e| {
                    e.all(|r| !r.as_str().is_some_and(|n| names.contains(&*n)))
                }),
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
