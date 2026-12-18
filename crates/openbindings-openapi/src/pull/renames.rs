//! Pair local schema references at corresponding positions of an offer and a held schema.
//! Unambiguous pairs also supply the document names used by new operations and schemas.
use super::through::{charge, parsed};
use crate::{Error, ErrorKind, Remedy, check};
use openbindings::{JsonRef, JsonValue, WorkControl};
use openbindings_schema_comparison::ComparisonContext;
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

pub(super) type Pair = (String, String);

pub(super) trait Proof {
    fn offered(&self, name: &str) -> bool;
    fn source_has_name(&self, name: &str) -> bool;
    fn held(&self, name: &str) -> bool;
    fn replaced(&self, name: &str) -> bool;
    fn alias(&self, _from: &str, _to: &str) -> bool {
        true
    }
    fn direct_only(&self) -> bool;
    fn direct_target(&self, from: &str) -> Option<String>;
    fn direct_names(&self, from: &str, to: &str) -> bool;
    fn can_compare(&self, left: usize, right: usize) -> bool;
    fn compare_named(&self, from: &str, to: &str) -> Result<super::Verdict, Error>;
    fn compare_branch(
        &self,
        left: JsonRef<'_>,
        right: JsonRef<'_>,
        names: &BTreeMap<String, String>,
    ) -> Result<super::Verdict, Error>;
}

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
        out.push_str(&value.text());
        return Ok(());
    };
    out.push('{');
    for (index, member) in members.enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&member.name.text());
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
        /// A value or member name as its own JSON text.
        Json(JsonRef<'a>),
        Text(&'a str),
    }
    let mut pending = vec![Write::Schema(schema)];
    while let Some(next) = pending.pop() {
        check(control)?;
        match next {
            Write::Text(text) => out.push_str(text),
            Write::Json(value) => out.push_str(&value.text()),
            Write::Array(value) => {
                let Some(items) = value.elements() else {
                    out.push_str(&value.text());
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
                    out.push_str(&value.text());
                    continue;
                };
                out.push('{');
                pending.push(Write::Text("}"));
                let start = pending.len();
                for field in fields {
                    check(control)?;
                    let name = field.name.as_str();
                    let name = name.as_deref().unwrap_or_default();
                    let value = field.value;
                    let action = match next {
                        Write::Map(_) => Write::Schema(value),
                        _ if matches!(name, "xml" | "externalDocs" | "example")
                            || name.starts_with("x-") =>
                        {
                            continue;
                        }
                        _ if MAPS.contains(&name) => Write::Map(value),
                        _ if CHILDREN.contains(&name) => Write::Schema(value),
                        _ if COMBINATORS.contains(&name) || name == "prefixItems" => {
                            Write::Array(value)
                        }
                        _ => Write::Json(value),
                    };
                    if pending.len() != start {
                        pending.push(Write::Text(","));
                    }
                    pending.push(Write::Json(field.name));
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
    pub fn target(&self, source: &str) -> Option<String> {
        let keys = self.targets.get(source)?;
        let target = keys.first()?;
        (!self.ambiguous(source, target)).then(|| target.clone())
    }

    pub fn mentions(&self, source: &str, target: &str) -> bool {
        self.targets.contains_key(source) || self.sources.contains_key(target)
    }

    pub fn ambiguous(&self, source: &str, target: &str) -> bool {
        self.targets.get(source).is_some_and(|keys| keys.len() > 1)
            || self.sources.get(target).is_some_and(|keys| keys.len() > 1)
    }
    /// Same-name evidence reserves that source schema. A held alias that
    /// points to several source schemas can no longer stand for all of them.
    pub fn disputed_aliases(&self) -> BTreeSet<Pair> {
        self.pairs()
            .filter(|(from, to)| {
                from != to && (self.targets[from].contains(from) || self.sources[to].len() > 1)
            })
            .collect()
    }
    pub fn names(&self) -> BTreeMap<String, String> {
        self.pairs()
            .filter(|(from, to)| from != to && !self.ambiguous(from, to))
            .map(|(from, to)| (from, crate::stop::quoted(&fragment(&to))))
            .collect()
    }
    pub fn message(&self, source: &str, target: &str) -> String {
        let list = |keys: &BTreeSet<String>| {
            keys.iter()
                .map(|key| crate::stop::quoted(key))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if let Some(keys) = self.targets.get(source).filter(|keys| keys.len() > 1) {
            format!(
                "The source schema {} corresponds to several schemas in the document ({}). Use one name for it.",
                crate::stop::quoted(source),
                list(keys)
            )
        } else {
            let keys = &self.sources[target];
            format!(
                "The document's schema {} corresponds to several source schemas ({}). Give each its own name.",
                crate::stop::quoted(target),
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
    replacements: Vec<(Range<usize>, Cow<'a, str>)>,
}
impl Alignment<'_> {
    pub fn without_uncertain_refs(
        &self,
        offered: JsonRef<'_>,
        held: JsonRef<'_>,
        budget: &Cell<usize>,
        control: &dyn WorkControl,
    ) -> Result<(Option<JsonValue>, Option<JsonValue>), Error> {
        let tokens = |names: &BTreeSet<String>| {
            names
                .iter()
                .map(|name| (name.clone(), r##""#/schemas/""##.to_owned()))
                .collect()
        };
        Ok((
            named(offered, &tokens(&self.uncertain_sources), budget, control)?,
            named(held, &tokens(&self.uncertain_targets), budget, control)?,
        ))
    }

    pub fn uncertainty(&self) -> Option<String> {
        if self.uncertain_sources.is_empty() {
            return None;
        }
        let references = |names: &BTreeSet<String>| {
            let mut shown = names
                .iter()
                .take(3)
                .map(|name| crate::stop::quoted(&fragment(name)))
                .collect::<Vec<_>>()
                .join(", ");
            if names.len() > 3 {
                shown.push_str(&format!(", and {} more", names.len() - 3));
            }
            shown
        };
        Some(format!(
            "Pull cannot match the source's references {} with the document's references {} inside a combinator. Use the same references in both.",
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
        charge(budget, bytes)?;
        let mut text = String::with_capacity(bytes);
        let mut cursor = 0;
        for (range, replacement) in self.replacements {
            text.push_str(&offered[cursor..range.start]);
            text.push_str(&replacement);
            cursor = range.end;
        }
        text.push_str(&offered[cursor..]);
        parsed(text).map(Some)
    }
}

/// Match static whole-entry references at named schema positions and tuple indices.
/// A multi-branch combinator aligns only uniquely identifiable branches. A nested resource does not
/// interpret `#/schemas/...` against the OpenBindings document.
pub(super) fn align<'a>(
    offered: JsonRef<'_>,
    held: JsonRef<'a>,
    proof: &impl Proof,
    control: &dyn WorkControl,
) -> Result<Alignment<'a>, Error> {
    let mut result = Alignment::default();
    let text = offered.text();
    if !text.contains("#/schemas/") {
        return Ok(result);
    }
    let mut pending = vec![(offered, held, None::<std::rc::Rc<BTreeMap<String, String>>>)];
    while let Some((left, right, allowed)) = pending.pop() {
        check(control)?;
        if [left, right]
            .iter()
            .any(|s| s.get("$id").is_some() || s.get("$schema").is_some())
        {
            continue;
        }
        // A singleton wrapper can expose a direct reference when the other side
        // has no wrapper. Two combinators still need evidence for their branches.
        let left_wrapper = singleton(left);
        let right_wrapper = singleton(right);
        if let (Some(inner), None) = (left_wrapper, right_wrapper)
            && !COMBINATORS
                .iter()
                .any(|keyword| right.get(keyword).is_some())
        {
            pending.push((inner, right, allowed));
            continue;
        }
        if let (None, Some(inner)) = (left_wrapper, right_wrapper)
            && !COMBINATORS
                .iter()
                .any(|keyword| left.get(keyword).is_some())
        {
            pending.push((left, inner, allowed));
            continue;
        }
        if let Some(reference) = left.get("$ref")
            && let Some(from) = reference
                .as_str()
                .and_then(spelled_key)
                .filter(|key| proof.offered(key))
            && let Some(target) = right.get("$ref")
            && let Some(to) = target
                .as_str()
                .and_then(spelled_key)
                .filter(|key| proof.held(key))
            && allowed.as_ref().is_none_or(|pairs| {
                from == to
                    || pairs
                        .get(from.as_ref())
                        .is_some_and(|target| target == to.as_ref())
            })
        {
            // A shared name reserves its own component. An authored alias can
            // still be proved when the shared name holds an unrelated schema.
            if from == to
                || proof.alias(&from, &to)
                    && !proof.source_has_name(&to)
                    && (!proof.held(&from) || proof.replaced(&from))
            {
                result.pairs.insert((from.to_string(), to.to_string()));
                if reference.as_str() != target.as_str() {
                    result
                        .retargeted
                        .insert((from.into_owned(), to.into_owned()));
                    let range = token_range(offered, &text, reference)?;
                    result.replacements.push((range, target.text()));
                }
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
                pending.extend(
                    a.filter_map(|m| Some((m.value, *b.get(&*m.name.as_str()?)?, allowed.clone()))),
                );
            }
        }
        for child in CHILDREN {
            if let (Some(a), Some(b)) = (left.get(child), right.get(child)) {
                pending.push((a, b, allowed.clone()));
            }
        }
        for keyword in COMBINATORS.into_iter().chain(["prefixItems"]) {
            let (Some(a), Some(b)) = (
                left.get(keyword).and_then(JsonRef::elements),
                right.get(keyword).and_then(JsonRef::elements),
            ) else {
                continue;
            };
            if keyword == "prefixItems" {
                pending.extend(a.zip(b).map(|(a, b)| (a, b, allowed.clone())));
            } else if !proof.direct_only() {
                let a: Vec<_> = a.collect();
                let b: Vec<_> = b.collect();
                let left_refs = standalone_refs(a.iter().copied());
                let right_refs = standalone_refs(b.iter().copied());
                let paired = |name: &str| {
                    proof.offered(name)
                        && proof.held(name)
                        && left_refs
                            .get(name)
                            .is_some_and(|count| Some(count) == right_refs.get(name))
                };
                for name in left_refs.keys().filter(|name| paired(name)) {
                    result.pairs.insert((name.to_string(), name.to_string()));
                }
                let remaining = |schema: &JsonRef<'_>| {
                    !standalone_ref(*schema).is_some_and(|name| paired(&name))
                };
                let a: Vec<_> = a.into_iter().filter(remaining).collect();
                let b: Vec<_> = b.into_iter().filter(remaining).collect();
                let from = references(a.iter().copied(), &|name| proof.offered(name), control)?;
                let to = references(b.iter().copied(), &|name| proof.held(name), control)?;
                result.pairs.extend(
                    from.union(&to)
                        .filter(|name| proof.offered(name) && proof.held(name))
                        .map(|name| (name.to_string(), name.to_string())),
                );
                let from: BTreeSet<_> = from.into_iter().filter(|name| !proof.held(name)).collect();
                let to: BTreeSet<_> = to
                    .into_iter()
                    .filter(|name| !proof.source_has_name(name))
                    .collect();
                if from.is_empty() || to.is_empty() {
                    continue;
                }

                let pairs = if let Some(allowed) = &allowed {
                    allowed.clone()
                } else {
                    std::rc::Rc::new(proved_names(&from, &to, proof, control)?)
                };
                // A branch is known by its position among the remaining branches. Separate
                // exports of equal branches can share an address or have different ones.
                let bare: BTreeMap<_, _> = b
                    .iter()
                    .enumerate()
                    .filter_map(|(j, &branch)| Some((standalone_ref(branch)?, (j, branch))))
                    .collect();
                let mut matched_left = BTreeSet::new();
                let mut matched_right = BTreeSet::new();
                for (i, &branch) in a.iter().enumerate() {
                    if let Some(name) = standalone_ref(branch)
                        && let Some(target) = pairs.get(name.as_ref())
                        && let Some(&(j, other)) = bare.get(target.as_str())
                    {
                        pending.push((branch, other, Some(pairs.clone())));
                        matched_left.insert(i);
                        matched_right.insert(j);
                    }
                }

                let inline = |schema: JsonRef<'_>| standalone_ref(schema).is_none();
                let mut left_inline = Vec::new();
                let mut right_inline = Vec::new();
                if !pairs.is_empty() {
                    for (i, &branch) in a.iter().enumerate().filter(|(_, s)| inline(**s)) {
                        let names = references(
                            std::iter::once(branch),
                            &|name| from.contains(name),
                            control,
                        )?;
                        if !names.is_empty()
                            && names.iter().all(|name| pairs.contains_key(name.as_ref()))
                        {
                            left_inline.push((i, branch, names));
                        }
                    }
                    for (j, &branch) in b.iter().enumerate().filter(|(_, s)| inline(**s)) {
                        let names = references(
                            std::iter::once(branch),
                            &|name| to.contains(name),
                            control,
                        )?;
                        if !names.is_empty() {
                            right_inline.push((j, branch, names));
                        }
                    }
                }
                if proof.can_compare(left_inline.len(), right_inline.len()) {
                    let fits = unique_pairs(left_inline.len(), right_inline.len(), |i, j| {
                        let (_, left, names) = &left_inline[i];
                        let (_, right, targets) = &right_inline[j];
                        if names.len() != targets.len()
                            || !names
                                .iter()
                                .all(|name| targets.contains(pairs[name.as_ref()].as_str()))
                        {
                            return Ok(super::Verdict::Different);
                        }
                        let names = names
                            .iter()
                            .map(|name| (name.to_string(), pairs[name.as_ref()].clone()))
                            .collect();
                        proof.compare_branch(*left, *right, &names)
                    })?;
                    for (i, j) in fits {
                        let (at_left, left, _) = left_inline[i];
                        let (at_right, right, _) = right_inline[j];
                        pending.push((left, right, Some(pairs.clone())));
                        matched_left.insert(at_left);
                        matched_right.insert(at_right);
                    }
                }
                let open_left = references(
                    a.into_iter()
                        .enumerate()
                        .filter(|(i, _)| !matched_left.contains(i))
                        .map(|(_, branch)| branch),
                    &|name| from.contains(name),
                    control,
                )?;
                let open_right = references(
                    b.into_iter()
                        .enumerate()
                        .filter(|(j, _)| !matched_right.contains(j))
                        .map(|(_, branch)| branch),
                    &|name| to.contains(name),
                    control,
                )?;
                if !open_left.is_empty() && !open_right.is_empty() {
                    result
                        .uncertain_sources
                        .extend(open_left.into_iter().map(Cow::into_owned));
                    result
                        .uncertain_targets
                        .extend(open_right.into_iter().map(Cow::into_owned));
                }
            }
        }
    }
    Ok(result)
}

/// Direct evidence takes priority. Only compare names with no direct match, and
/// require a unique comparison in both directions.
fn proved_names(
    from: &BTreeSet<Cow<'_, str>>,
    to: &BTreeSet<Cow<'_, str>>,
    proof: &impl Proof,
    control: &dyn WorkControl,
) -> Result<BTreeMap<String, String>, Error> {
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut pairs = BTreeMap::new();
    for source in from {
        check(control)?;
        if let Some(target) = proof
            .direct_target(source)
            .filter(|key| to.contains(key.as_str()))
        {
            pairs.insert(source.to_string(), target);
        } else if !proof.direct_names(source, "") {
            left.push(source.as_ref());
        }
    }
    for target in to {
        if !proof.direct_names("", target) {
            right.push(target.as_ref());
        }
    }
    if proof.can_compare(left.len(), right.len()) {
        for (i, j) in unique_pairs(left.len(), right.len(), |i, j| {
            if proof.alias(left[i], right[j]) {
                proof.compare_named(left[i], right[j])
            } else {
                Ok(super::Verdict::Different)
            }
        })? {
            pairs.insert(left[i].to_owned(), right[j].to_owned());
        }
    }
    Ok(pairs)
}

/// A comparison that cannot finish leaves its candidate possible, so it cannot
/// establish uniqueness for another candidate in either direction.
fn unique_pairs(
    left: usize,
    right: usize,
    mut compare: impl FnMut(usize, usize) -> Result<super::Verdict, Error>,
) -> Result<Vec<(usize, usize)>, Error> {
    if left == 0 || right == 0 {
        return Ok(Vec::new());
    }
    let mut left_fits = vec![0u32; left];
    let mut right_fits = vec![0u32; right];
    let mut same = Vec::new();
    for (i, l) in left_fits.iter_mut().enumerate() {
        for (j, r) in right_fits.iter_mut().enumerate() {
            match compare(i, j)? {
                super::Verdict::Same => same.push((i, j)),
                super::Verdict::Different => continue,
                super::Verdict::Unassessed => {}
            }
            *l += 1;
            *r += 1;
        }
    }
    same.retain(|&(i, j)| left_fits[i] == 1 && right_fits[j] == 1);
    Ok(same)
}

fn standalone_ref(schema: JsonRef<'_>) -> Option<Cow<'_, str>> {
    let mut members = schema.members()?;
    let member = members.next()?;
    if members.len() != 0 || member.name.as_str().as_deref() != Some("$ref") {
        return None;
    }
    spelled_key(member.value.as_str()?)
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
        if COMBINATORS.contains(&&*member.name.as_str()?) {
            let mut children = member.value.elements()?;
            if children.len() == 1 {
                return children.next();
            }
        }
    }
    None
}

/// Escape the pointer token first, then encode it for a URI fragment.
pub(super) fn fragment(key: &str) -> String {
    let mut result = String::from("#/schemas/");
    for byte in crate::request::pointer_token(key).bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            result.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(result, "%{byte:02X}").expect("writing to a String");
        }
    }
    result
}

pub(super) fn key(spelling: &str) -> Option<Cow<'_, str>> {
    if !spelling.contains(['%', '~']) {
        return spelling
            .strip_prefix("#/schemas/")
            .filter(|name| !name.is_empty() && !name.contains('/'))
            .map(Cow::Borrowed);
    }
    if !spelling.starts_with('#') {
        return None;
    }
    let uri = fluent_uri::UriRef::parse(spelling).ok()?;
    let pointer = uri.fragment()?.decode().to_string().ok()?;
    let token = pointer.strip_prefix("/schemas/")?;
    if token.is_empty()
        || token.contains('/')
        || token.split('~').skip(1).any(|p| !p.starts_with(['0', '1']))
    {
        return None;
    }
    Some(Cow::Owned(token.replace("~1", "/").replace("~0", "~")))
}

/// [`key`] for a reference string that may be owned by the caller.
pub(super) fn spelled_key(spelling: Cow<'_, str>) -> Option<Cow<'_, str>> {
    match spelling {
        Cow::Borrowed(spelling) => key(spelling),
        Cow::Owned(spelling) => key(&spelling).map(|name| Cow::Owned(name.into_owned())),
    }
}

#[test]
fn opaque_schema_keys_round_trip() {
    for name in ["a/b", "a~1b", "a%2Fb", "é", "e\u{301}", "\0", "# ?"] {
        assert_eq!(key(&fragment(name)).as_deref(), Some(name));
    }
    for not_a_key in ["#/schemas/a/b", "#/schemas/a%2Fb", "#/schemas/a~2"] {
        assert!(key(not_a_key).is_none());
    }
}

/// The schema names `schemas` refer to that `accepts` takes.
pub(super) fn references<'a>(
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
    let text = schema.text();
    if names.is_empty() || !text.contains("#/schemas/") {
        return Ok(None);
    }
    let mut replacements = Vec::new();
    walk_refs(std::iter::once(schema), control, |reference, name| {
        if let Some(token) = names.get(name.as_ref()) {
            let range = token_range(schema, &text, reference);
            replacements.push(range.map(|range| (range, Cow::Borrowed(token.as_str()))));
        }
    })?;
    let alignment = Alignment {
        replacements: replacements.into_iter().collect::<Result<_, _>>()?,
        ..Alignment::default()
    };
    alignment.rewritten(&text, budget)
}

/// Where `token`, a node under `root`, is spelled in `text`, what `root` exports. Nodes of
/// one value are located in the text its root exports, exact or canonical, so the token
/// starts where its offset passes the root's. Exports are separate buffers, so their
/// addresses say nothing. A token not spelled there refuses the comparison.
fn token_range(root: JsonRef<'_>, text: &str, token: JsonRef<'_>) -> Result<Range<usize>, Error> {
    let spelled = token.text();
    token
        .location()
        .byte_offset
        .checked_sub(root.location().byte_offset)
        .and_then(|start| Some(start..start.checked_add(spelled.len())?))
        .filter(|range| text.get(range.clone()) == Some(&*spelled))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Unsupported,
                "comparison-unavailable",
                Remedy::implementation("comparison of the held and offered schemas"),
            )
        })
}

pub(super) fn walk_refs<'a>(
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
            && let Some(name) = reference.as_str().and_then(spelled_key)
        {
            visit(reference, name);
        }
        for scope in MAPS {
            if let Some(members) = schema.get(scope).and_then(JsonRef::members) {
                pending.extend(members.map(|m| m.value));
            }
        }
        let children = CHILDREN.into_iter().chain(["contentSchema"]);
        pending.extend(children.filter_map(|child| schema.get(child)));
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

    struct TestProof;

    impl Proof for TestProof {
        fn offered(&self, name: &str) -> bool {
            matches!(name, "Source" | "Other")
        }
        fn source_has_name(&self, name: &str) -> bool {
            self.offered(name)
        }
        fn held(&self, name: &str) -> bool {
            matches!(name, "Stored" | "Extra")
        }
        fn replaced(&self, _: &str) -> bool {
            false
        }
        fn direct_only(&self) -> bool {
            false
        }
        fn direct_target(&self, from: &str) -> Option<String> {
            (from == "Source").then(|| "Stored".to_owned())
        }
        fn direct_names(&self, from: &str, to: &str) -> bool {
            from == "Source" || to == "Stored"
        }
        fn can_compare(&self, _: usize, _: usize) -> bool {
            false
        }
        fn compare_named(&self, _: &str, _: &str) -> Result<super::super::Verdict, Error> {
            unreachable!()
        }
        fn compare_branch(
            &self,
            _: JsonRef<'_>,
            _: JsonRef<'_>,
            _: &BTreeMap<String, String>,
        ) -> Result<super::super::Verdict, Error> {
            unreachable!()
        }
    }

    #[test]
    fn uncertain_branches_do_not_erase_an_independent_pair() {
        let offered = parsed(r##"{"properties":{"id":{"$ref":"#/schemas/Source"}},"anyOf":[{"$ref":"#/schemas/Source"},{"$ref":"#/schemas/Other"}]}"##.into()).unwrap();
        let held = parsed(r##"{"properties":{"id":{"$ref":"#/schemas/Stored"}},"anyOf":[{"$ref":"#/schemas/Stored"},{"$ref":"#/schemas/Extra"}]}"##.into()).unwrap();
        let alignment = align(
            offered.view(),
            held.view(),
            &TestProof,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let mut matches = Correspondences::default();
        for pair in &alignment.pairs {
            matches.insert(pair);
        }
        assert_eq!(matches.names()["Source"], r##""#/schemas/Stored""##);
        let message = alignment.uncertainty().unwrap();
        assert!(message.contains("#/schemas/Other"));
        assert!(message.contains("#/schemas/Extra"));
    }

    /// A selection after a sibling that spells the same reference, as a native value and as
    /// exact parsed text.
    fn selections(exact: &str) -> [JsonValue; 2] {
        let sibling = serde_json_compat::json!({"anyOf": [{"$ref": "#/schemas/Source"}]});
        let selected: serde_json_compat::Value = serde_json_compat::from_str(exact).unwrap();
        let native = serde_json_compat::json!({"before": sibling.clone(), "selected": selected});
        [
            JsonValue::from_native(&native).unwrap(),
            parsed(format!(r#"{{"before":{sibling},"selected":{exact}}}"#)).unwrap(),
        ]
    }

    fn string_at(value: &JsonValue, path: &[&str]) -> Option<String> {
        let mut node = value.view();
        for name in path {
            node = node.get(name)?;
        }
        node.as_str().map(Cow::into_owned)
    }

    #[test]
    fn named_rewrites_equal_references_of_native_and_exact_selections() {
        let exact = r##"{ "properties" : { "a" : {"$ref":"#/schemas/Source"}, "b": {"$ref" : "#/schemas/Source"} }, "const": {"$ref":"#/schemas/Source"} }"##;
        let stored = r##""#/schemas/Stored""##.to_owned();
        let names = BTreeMap::from([("Source".to_owned(), stored)]);
        let control = std::sync::atomic::AtomicBool::new(false);
        let [native, exact_value] = selections(exact);
        for value in [&native, &exact_value] {
            let selected = value.view().get("selected").unwrap();
            let budget = Cell::new(usize::MAX);
            let renamed = named(selected, &names, &budget, &control).unwrap().unwrap();
            for member in ["a", "b"] {
                let at = string_at(&renamed, &["properties", member, "$ref"]);
                assert_eq!(at.as_deref(), Some("#/schemas/Stored"));
            }
            // Instance data spelling a reference keeps it.
            let kept = string_at(&renamed, &["const", "$ref"]);
            assert_eq!(kept.as_deref(), Some("#/schemas/Source"));
            if std::ptr::eq(value, &exact_value) {
                assert_eq!(
                    renamed.text(),
                    exact.replacen("Source", "Stored", 2),
                    "the exact spelling around each token is kept"
                );
            }
        }
    }

    #[test]
    fn equal_branches_of_native_and_exact_selections_match_by_position() {
        let exact = r##"{"anyOf":[{"$ref":"#/schemas/Source"}, {"$ref":"#/schemas/Source"}],"const":{"$ref":"#/schemas/Source"}}"##;
        let held = parsed(
            r##"{"anyOf":[{"$ref":"#/schemas/Stored"},{"$ref":"#/schemas/Stored"}]}"##.into(),
        )
        .unwrap();
        let control = std::sync::atomic::AtomicBool::new(false);
        let [native, exact_value] = selections(exact);
        for value in [&native, &exact_value] {
            let selected = value.view().get("selected").unwrap();
            let alignment = align(selected, held.view(), &TestProof, &control).unwrap();
            // Both offered branches are matched, so no reference is left open.
            assert!(alignment.uncertainty().is_none());
            let pair = ("Source".to_owned(), "Stored".to_owned());
            assert_eq!(alignment.retargeted, BTreeSet::from([pair]));
            let budget = Cell::new(usize::MAX);
            let rewritten = alignment
                .rewritten(&selected.text(), &budget)
                .unwrap()
                .unwrap();
            let branches = rewritten.view().get("anyOf").and_then(JsonRef::elements);
            let branches: Vec<_> = branches.unwrap().collect();
            assert_eq!(branches.len(), 2);
            for branch in branches {
                let at = branch.get("$ref").and_then(|r| r.as_str());
                assert_eq!(at.as_deref(), Some("#/schemas/Stored"));
            }
            let kept = string_at(&rewritten, &["const", "$ref"]);
            assert_eq!(kept.as_deref(), Some("#/schemas/Source"));
            if std::ptr::eq(value, &exact_value) {
                assert_eq!(rewritten.text(), exact.replacen("Source", "Stored", 2));
            }
        }
    }

    #[test]
    fn a_token_outside_its_root_refuses_instead_of_underflowing() {
        for value in selections(r##"{"$ref":"#/schemas/Source"}"##) {
            let before = value.view().get("before").unwrap();
            let selected = value.view().get("selected").unwrap();
            let earlier = before.get("anyOf").and_then(JsonRef::elements);
            let earlier = earlier.unwrap().next().unwrap().get("$ref").unwrap();
            let later = selected.get("$ref").unwrap();
            for (root, token) in [(selected, earlier), (before, later)] {
                let refused = token_range(root, &root.text(), token).unwrap_err();
                assert_eq!(refused.code(), "comparison-unavailable");
            }
            let range = token_range(selected, &selected.text(), later).unwrap();
            assert_eq!(&selected.text()[range], r##""#/schemas/Source""##);
        }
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
