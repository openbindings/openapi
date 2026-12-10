//! Pair local schema references at corresponding positions of an offer and a held schema.
//! Unambiguous pairs also supply the document names used by new operations and schemas.
use crate::{Error, ErrorKind, check};
use openbindings::{JsonRef, JsonValue, WorkControl};
use openbindings_schema_comparison::ComparisonContext;
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

pub(super) type Pair = (String, String);

/// The comparison already ignores JSON Schema annotations. Remove the OpenAPI
/// annotations it treats as unknown keywords, only at actual schema positions.
/// The comparison can still follow references to any operation or named schema.
pub(super) fn annotation_context(
    document: JsonRef<'_>,
    control: &dyn WorkControl,
) -> Result<ComparisonContext, Error> {
    let mut out = String::from(r#"{"openbindings":"0.2.0","schemas":"#);
    write_members(document.get("schemas"), &mut out, |schema, out| {
        write_schema(schema, out, control)
    })?;
    out.push_str(r#","operations":"#);
    write_members(document.get("operations"), &mut out, |operation, out| {
        out.push('{');
        let mut first = true;
        for slot in ["input", "output"] {
            if let Some(schema) = operation.get(slot) {
                if !first {
                    out.push(',');
                }
                first = false;
                out.push('"');
                out.push_str(slot);
                out.push_str("\":");
                write_schema(schema, out, control)?;
            }
        }
        out.push('}');
        Ok(())
    })?;
    out.push('}');
    Ok(ComparisonContext::new(parsed(out)?))
}

pub(super) fn without_openapi_annotations(
    schema: JsonRef<'_>,
    control: &dyn WorkControl,
) -> Result<JsonValue, Error> {
    let mut out = String::new();
    write_schema(schema, &mut out, control)?;
    parsed(out)
}

fn parsed(out: String) -> Result<JsonValue, Error> {
    JsonValue::parse_owned_with_limits(out.into_bytes(), crate::admitted_json_limits()).map_err(
        |_| {
            Error::new(
                ErrorKind::Limit,
                "pull-result-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            )
        },
    )
}

fn write_members(
    value: Option<JsonRef<'_>>,
    out: &mut String,
    mut write: impl FnMut(JsonRef<'_>, &mut String) -> Result<(), Error>,
) -> Result<(), Error> {
    let Some(value) = value else {
        out.push_str("{}");
        return Ok(());
    };
    let Some(members) = value.members() else {
        out.push_str(value.text());
        return Ok(());
    };
    out.push('{');
    for (index, member) in members.enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(member.name.text());
        out.push(':');
        write(member.value, out)?;
    }
    out.push('}');
    Ok(())
}

fn write_schema<'a>(
    schema: JsonRef<'a>,
    out: &mut String,
    control: &dyn WorkControl,
) -> Result<(), Error> {
    #[derive(Clone, Copy)]
    enum Write<'a> {
        Schema(JsonRef<'a>),
        Map(JsonRef<'a>),
        Array(JsonRef<'a>),
        Text(&'a str),
    }
    let mut pending = vec![Write::Schema(schema)];
    while let Some(next) = pending.pop() {
        check(control)?;
        match next {
            Write::Text(text) => out.push_str(text),
            Write::Array(value) => {
                let Some(items) = value.elements() else {
                    out.push_str(value.text());
                    continue;
                };
                out.push('[');
                pending.push(Write::Text("]"));
                let start = pending.len();
                for (index, item) in items.enumerate() {
                    check(control)?;
                    if index != 0 {
                        pending.push(Write::Text(","));
                    }
                    pending.push(Write::Schema(item));
                }
                pending[start..].reverse();
            }
            Write::Schema(value) | Write::Map(value) => {
                let Some(fields) = value.members() else {
                    out.push_str(value.text());
                    continue;
                };
                out.push('{');
                pending.push(Write::Text("}"));
                let start = pending.len();
                for field in fields {
                    check(control)?;
                    let name = field.name.as_str().unwrap_or_default();
                    let value = field.value;
                    let action = match next {
                        Write::Map(_) => Write::Schema(value),
                        _ if matches!(name, "xml" | "externalDocs" | "example") => continue,
                        _ if MAPS.contains(&name) => Write::Map(value),
                        _ if CHILDREN.contains(&name) => Write::Schema(value),
                        _ if COMBINATORS.contains(&name) || name == "prefixItems" => {
                            Write::Array(value)
                        }
                        _ => Write::Text(value.text()),
                    };
                    if pending.len() != start {
                        pending.push(Write::Text(","));
                    }
                    pending.push(Write::Text(field.name.text()));
                    pending.push(Write::Text(":"));
                    pending.push(action);
                }
                pending[start..].reverse();
            }
        }
    }
    Ok(())
}

const MAPS: [&str; 4] = [
    "properties",
    "dependentSchemas",
    "patternProperties",
    "$defs",
];
const CHILDREN: [&str; 10] = [
    "items",
    "additionalProperties",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "unevaluatedItems",
    "unevaluatedProperties",
];
const COMBINATORS: [&str; 3] = ["allOf", "oneOf", "anyOf"];

pub(super) const AMBIGUOUS: &str = "schema-reference-ambiguous";

#[derive(Default, Clone)]
pub(super) struct Correspondences {
    targets: BTreeMap<String, BTreeSet<String>>,
    sources: BTreeMap<String, BTreeSet<String>>,
}
impl Correspondences {
    pub fn pairs(&self) -> impl Iterator<Item = Pair> + '_ {
        self.targets.iter().flat_map(|(source, targets)| {
            targets
                .iter()
                .map(|target| (source.clone(), target.clone()))
        })
    }
    pub fn insert(&mut self, (source, target): &Pair) {
        self.targets
            .entry(source.clone())
            .or_default()
            .insert(target.clone());
        self.sources
            .entry(target.clone())
            .or_default()
            .insert(source.clone());
    }
    pub fn ambiguous(&self, source: &str, target: &str) -> bool {
        self.targets.get(source).is_some_and(|keys| keys.len() > 1)
            || self.sources.get(target).is_some_and(|keys| keys.len() > 1)
    }
    pub fn names(&self) -> Result<BTreeMap<String, String>, Error> {
        self.pairs()
            .filter(|(from, to)| from != to && !self.ambiguous(from, to))
            .map(|(from, to)| Ok((from, super::text(&format!("#/schemas/{to}"))?.0)))
            .collect()
    }
    pub fn message(&self, source: &str, target: &str) -> String {
        let list = |keys: &BTreeSet<String>| {
            keys.iter()
                .map(|key| crate::stop::quoted(&format!("#/schemas/{key}")))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if let Some(keys) = self.targets.get(source).filter(|keys| keys.len() > 1) {
            format!(
                "The source schema {} corresponds to several schema names in the document (references {}). Use the intended name for every reference to this source schema.",
                crate::stop::quoted(source),
                list(keys)
            )
        } else {
            let keys = &self.sources[target];
            format!(
                "The document's schema {} is used by {} and corresponds to several source schemas (projected references {}). Give the source schemas distinct names in the interface.",
                crate::stop::quoted(target),
                crate::stop::quoted(&format!("#/schemas/{target}")),
                list(keys)
            )
        }
    }
}
#[derive(Default)]
pub(super) struct Alignment<'a> {
    pub pairs: BTreeSet<Pair>,
    pub retargeted: BTreeSet<Pair>,
    uncertain_sources: BTreeSet<String>,
    uncertain_targets: BTreeSet<String>,
    replacements: Vec<(Range<usize>, &'a str)>,
}
impl Alignment<'_> {
    pub fn uncertainty(&self) -> Option<String> {
        if self.uncertain_sources.is_empty() {
            return None;
        }
        let references = |names: &BTreeSet<String>| {
            names
                .iter()
                .map(|name| crate::stop::quoted(&format!("#/schemas/{name}")))
                .collect::<Vec<_>>()
                .join(", ")
        };
        Some(format!(
            "Pull cannot establish correspondence between the projected references {} and the document's references {} in the combinator branches. Give the corresponding branches matching schema references.",
            references(&self.uncertain_sources),
            references(&self.uncertain_targets),
        ))
    }

    pub fn rewritten(
        mut self,
        offered: &str,
        budget: &Cell<usize>,
    ) -> Result<Option<JsonValue>, Error> {
        if self.replacements.is_empty() {
            return Ok(None);
        }
        self.replacements.sort_by_key(|(range, _)| range.start);
        let replaced: usize = self.replacements.iter().map(|(range, _)| range.len()).sum();
        let inserted = self
            .replacements
            .iter()
            .fold(0usize, |len, (_, token)| len.saturating_add(token.len()));
        let bytes = (offered.len() - replaced).saturating_add(inserted);
        super::through::charge(budget, bytes)?;
        let mut text = String::with_capacity(bytes);
        let mut cursor = 0;
        for (range, replacement) in self.replacements {
            text.push_str(&offered[cursor..range.start]);
            text.push_str(replacement);
            cursor = range.end;
        }
        text.push_str(&offered[cursor..]);
        let value =
            JsonValue::parse_with_limits(text, crate::admitted_json_limits()).map_err(|_| {
                Error::new(
                    ErrorKind::Limit,
                    "pull-result-limit",
                    crate::Remedy::implementation_limit("result_bytes"),
                )
            })?;
        Ok(Some(value))
    }
}

/// Match static whole-entry references at named schema positions and tuple indices.
/// A multi-branch combinator aligns only uniquely identifiable branches. A nested resource does not
/// interpret `#/schemas/...` against the OpenBindings document.
pub(super) fn align<'a>(
    offered: JsonRef<'_>,
    held: JsonRef<'a>,
    is_offered: &impl Fn(&str) -> bool,
    is_held: &impl Fn(&str) -> bool,
    control: &dyn WorkControl,
) -> Result<Alignment<'a>, Error> {
    let mut result = Alignment::default();
    if !offered.text().contains("#/schemas/") {
        return Ok(result);
    }
    let start = offered.text().as_ptr().addr();
    let mut pending = vec![(offered, held)];
    while let Some((left, right)) = pending.pop() {
        check(control)?;
        if [left, right]
            .iter()
            .any(|s| s.get("$id").is_some() || s.get("$schema").is_some())
        {
            continue;
        }
        // A schema consisting of a singleton combinator can expose the same reference
        // on either side of the wrapper. There are no sibling constraints to align.
        if let Some(inner) = singleton(left) {
            pending.push((inner, right));
            continue;
        }
        if let Some(inner) = singleton(right) {
            pending.push((left, inner));
            continue;
        }
        if let Some(reference) = left.get("$ref")
            && let Some(from) = reference
                .as_str()
                .and_then(key)
                .filter(|key| is_offered(key))
            && let Some(target) = right.get("$ref")
            && let Some(to) = target.as_str().and_then(key).filter(|key| is_held(key))
        {
            result.pairs.insert((from.to_string(), to.to_string()));
            if reference.as_str() != target.as_str() {
                result
                    .retargeted
                    .insert((from.into_owned(), to.into_owned()));
                // Each token here is a view of the offered root's exact source text.
                let offset = reference.text().as_ptr().addr() - start;
                let range = offset..offset + reference.text().len();
                result.replacements.push((range, target.text()));
            }
        }
        for scope in MAPS {
            if let (Some(a), Some(b)) = (
                left.get(scope).and_then(JsonRef::members),
                right.get(scope).and_then(JsonRef::members),
            ) {
                let b: BTreeMap<_, _> = b
                    .filter_map(|m| Some((m.name.as_str()?, m.value)))
                    .collect();
                pending.extend(a.filter_map(|m| Some((m.value, *b.get(m.name.as_str()?)?))));
            }
        }
        for child in CHILDREN {
            if let (Some(a), Some(b)) = (left.get(child), right.get(child)) {
                pending.push((a, b));
            }
        }
        for keyword in COMBINATORS.into_iter().chain(["prefixItems"]) {
            let (Some(mut a), Some(mut b)) = (
                left.get(keyword).and_then(JsonRef::elements),
                right.get(keyword).and_then(JsonRef::elements),
            ) else {
                continue;
            };
            if keyword == "prefixItems" {
                pending.extend(a.zip(b));
            } else if a.len() == 1 && b.len() == 1 {
                pending.extend(a.next().zip(b.next()));
            } else {
                // A branch consisting solely of the same reference on both sides
                // has an identity even when the author inlines or reorders a sibling.
                let a: Vec<_> = a.collect();
                let b: Vec<_> = b.collect();
                let left = standalone_refs(a.iter().copied());
                let right = standalone_refs(b.iter().copied());
                let paired = |name: &str| {
                    left.get(name)
                        .is_some_and(|count| Some(count) == right.get(name))
                };
                for name in left
                    .keys()
                    .filter(|name| paired(name) && is_offered(name) && is_held(name))
                {
                    result.pairs.insert((name.to_string(), name.to_string()));
                }
                let remaining = |schema: &JsonRef<'_>| {
                    !standalone_ref(*schema).is_some_and(|name| paired(&name))
                };
                let mut left = branch_groups(a.into_iter().filter(remaining), control)?;
                let mut right = branch_groups(b.into_iter().filter(remaining), control)?;
                left.retain(|shape, a| {
                    if let [a] = a.as_slice()
                        && let Some(b) = right.get(shape)
                        && let [b] = b.as_slice()
                    {
                        pending.push((*a, *b));
                        right.remove(shape);
                        return false;
                    }
                    true
                });
                let from = references(left.into_values().flatten(), is_offered, control)?;
                let to = references(right.into_values().flatten(), is_held, control)?;
                if !from.is_empty() && !to.is_empty() && from != to {
                    result
                        .uncertain_sources
                        .extend(from.into_iter().map(Cow::into_owned));
                    result
                        .uncertain_targets
                        .extend(to.into_iter().map(Cow::into_owned));
                }
            }
        }
    }
    Ok(result)
}

/// An unordered branch can align when its schema positions distinguish it on both
/// sides. Repeated layouts lack that evidence. Named maps distinguish object branches,
/// and primitive type and boolean assertions distinguish leaves.
type BranchLayout<'a> = Vec<(&'a str, Vec<&'a str>)>;

fn branch_groups<'a>(
    branches: impl Iterator<Item = JsonRef<'a>>,
    control: &dyn WorkControl,
) -> Result<BTreeMap<BranchLayout<'a>, Vec<JsonRef<'a>>>, Error> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for branch in branches {
        check(control)?;
        let mut layout = Vec::new();
        if let Some(members) = branch.members() {
            for member in members {
                check(control)?;
                let Some(name) = member.name.as_str() else {
                    continue;
                };
                let mut positions = if MAPS.contains(&name) {
                    member
                        .value
                        .members()
                        .into_iter()
                        .flatten()
                        .filter_map(|field| field.name.as_str())
                        .collect::<Vec<_>>()
                } else if name == "type" {
                    member
                        .value
                        .as_str()
                        .into_iter()
                        .chain(
                            member
                                .value
                                .elements()
                                .into_iter()
                                .flatten()
                                .filter_map(JsonRef::as_str),
                        )
                        .collect()
                } else if name == "$ref"
                    || CHILDREN.contains(&name)
                    || COMBINATORS.contains(&name)
                    || name == "prefixItems"
                {
                    Vec::new()
                } else {
                    continue;
                };
                positions.sort_unstable();
                layout.push((name, positions));
            }
            layout.sort_unstable();
        } else {
            layout.push((branch.text(), Vec::new()));
        }
        groups.entry(layout).or_default().push(branch);
    }
    Ok(groups)
}

fn standalone_ref(schema: JsonRef<'_>) -> Option<Cow<'_, str>> {
    let mut members = schema.members()?;
    let member = members.next()?;
    if members.len() != 0 || member.name.as_str() != Some("$ref") {
        return None;
    }
    key(member.value.as_str()?)
}

fn standalone_refs<'a>(
    branches: impl Iterator<Item = JsonRef<'a>>,
) -> BTreeMap<Cow<'a, str>, usize> {
    let mut counts = BTreeMap::new();
    for name in branches.filter_map(standalone_ref) {
        *counts.entry(name).or_default() += 1;
    }
    counts
}

fn singleton(schema: JsonRef<'_>) -> Option<JsonRef<'_>> {
    let mut members = schema.members()?;
    if members.len() == 1 {
        let member = members.next()?;
        if COMBINATORS.contains(&member.name.as_str()?) {
            let mut children = member.value.elements()?;
            if children.len() == 1 {
                return children.next();
            }
        }
    }
    None
}

pub(super) fn key(spelling: &str) -> Option<Cow<'_, str>> {
    if !spelling.contains('%') {
        return spelling.strip_prefix("#/schemas/").map(Cow::Borrowed);
    }
    if !spelling.starts_with('#') {
        return None;
    }
    let uri = fluent_uri::UriRef::parse(spelling).ok()?;
    let pointer = uri.fragment()?.decode().to_string().ok()?;
    Some(Cow::Owned(pointer.strip_prefix("/schemas/")?.to_owned()))
}

fn references<'a>(
    schemas: impl Iterator<Item = JsonRef<'a>>,
    accepts: &impl Fn(&str) -> bool,
    control: &dyn WorkControl,
) -> Result<BTreeSet<Cow<'a, str>>, Error> {
    let mut result = BTreeSet::new();
    walk_refs(schemas, control, |_, name| {
        if accepts(&name) {
            result.insert(name);
        }
    })?;
    Ok(result)
}

/// Rewrite only local references in schema positions. Annotations and instance data
/// can contain objects spelling the same reference and keep their exact text.
pub(super) fn named(
    schema: JsonRef<'_>,
    names: &BTreeMap<String, String>,
    budget: &Cell<usize>,
    control: &dyn WorkControl,
) -> Result<Option<JsonValue>, Error> {
    if names.is_empty() || !schema.text().contains("#/schemas/") {
        return Ok(None);
    }
    let start = schema.text().as_ptr().addr();
    let mut alignment = Alignment::default();
    walk_refs(std::iter::once(schema), control, |reference, name| {
        if let Some(token) = names.get(name.as_ref()) {
            let offset = reference.text().as_ptr().addr() - start;
            alignment
                .replacements
                .push((offset..offset + reference.text().len(), token));
        }
    })?;
    alignment.rewritten(schema.text(), budget)
}

fn walk_refs<'a>(
    schemas: impl Iterator<Item = JsonRef<'a>>,
    control: &dyn WorkControl,
    mut visit: impl FnMut(JsonRef<'a>, Cow<'a, str>),
) -> Result<(), Error> {
    let mut pending: Vec<_> = schemas.collect();
    while let Some(schema) = pending.pop() {
        check(control)?;
        if schema.get("$id").is_some() || schema.get("$schema").is_some() {
            continue;
        }
        if let Some(reference) = schema.get("$ref")
            && let Some(name) = reference.as_str().and_then(key)
        {
            visit(reference, name);
        }
        for scope in MAPS {
            if let Some(members) = schema.get(scope).and_then(JsonRef::members) {
                pending.extend(members.map(|m| m.value));
            }
        }
        pending.extend(CHILDREN.into_iter().filter_map(|child| schema.get(child)));
        for keyword in COMBINATORS.into_iter().chain(["prefixItems"]) {
            pending.extend(
                schema
                    .get(keyword)
                    .and_then(JsonRef::elements)
                    .into_iter()
                    .flatten(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_branches_do_not_erase_an_independent_pair() {
        let offered = parsed(r##"{"properties":{"id":{"$ref":"#/schemas/Source"}},"anyOf":[{"$ref":"#/schemas/Source"},{"$ref":"#/schemas/Other"}]}"##.into()).unwrap();
        let held = parsed(r##"{"properties":{"id":{"$ref":"#/schemas/Stored"}},"anyOf":[{"$ref":"#/schemas/Stored"},{"$ref":"#/schemas/Extra"}]}"##.into()).unwrap();
        let alignment = align(
            offered.view(),
            held.view(),
            &|_| true,
            &|_| true,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let mut matches = Correspondences::default();
        for pair in &alignment.pairs {
            matches.insert(pair);
        }
        assert_eq!(
            matches.names().unwrap()["Source"],
            r##""#/schemas/Stored""##
        );
        let message = alignment.uncertainty().unwrap();
        assert!(message.contains("#/schemas/Other"));
        assert!(message.contains("#/schemas/Extra"));
    }

    #[test]
    fn annotation_comparison_visits_deep_stored_schemas_on_a_small_stack() {
        let depth = 2 * dynamic_openapi_client::Limits::default().depth.max(4_096);
        let schema = format!(
            r#"{}{{"xml":{{"name":"removed"}},"const":{{"xml":true}}}}{}"#,
            r#"{"items":"#.repeat(depth),
            "}".repeat(depth),
        );
        let schema = parsed(schema).unwrap();
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let stripped = without_openapi_annotations(
                    schema.view(),
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .unwrap();
                let mut leaf = stripped.view();
                for _ in 0..depth {
                    leaf = leaf.get("items").unwrap();
                }
                assert!(leaf.get("xml").is_none());
                assert_eq!(leaf.get("const").unwrap().text(), r#"{"xml":true}"#);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
