//! The target named by an existing binding and its positional path-slot correspondence.
use super::{Error, analysis, limit};
use crate::binding::BindingData;
use openbindings::{Binding, Document, Edit, JsonRef, JsonValue};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Matches {
    pub bindings: Vec<(Binding, Bound)>,
    pub bound: BTreeSet<usize>,
}

pub(super) enum Bound {
    Unrecognized,
    Absent,
    Target(usize, Identity),
}

pub(super) enum Identity {
    Exact,
    Template,
    OperationId,
}

type Templates<'a> = BTreeMap<(String, &'a str), usize>;

pub(super) fn templates(prepared: &analysis::Prepared) -> Templates<'_> {
    prepared
        .units
        .iter()
        .enumerate()
        .filter_map(|(index, unit)| {
            let (path, method) = unit.target();
            // OA31-027 excludes both Paths keys even when they declare different methods.
            (path.contains('{') && unit.profile.as_ref().err() != Some(&"path-template-ambiguous"))
                .then(|| ((analysis::hierarchy(path), method), index))
        })
        .collect()
}

pub(super) fn find(
    prepared: &analysis::Prepared,
    templates: &Templates<'_>,
    binding: &Binding,
) -> Bound {
    let Some(data) = binding.data() else {
        return Bound::Unrecognized;
    };
    let field = |name| data.get(name).and_then(|v| v.as_str());
    let (Some(path), Some(method)) = (field("path"), field("method")) else {
        return Bound::Unrecognized;
    };
    if let Some((index, _)) = prepared.unit(path, method) {
        Bound::Target(index, Identity::Exact)
    } else if path.contains('{')
        && let Some(&index) = templates.get(&(analysis::hierarchy(path), method))
    {
        Bound::Target(index, Identity::Template)
    } else {
        Bound::Absent
    }
}

/// Read every slot from the original map before applying the edits, including swaps.
/// Two positions renamed to one slot must have had the same source of values.
pub(super) fn rename_slots(
    raw: &JsonValue,
    data: &BindingData<'_>,
    path: &str,
    method: &str,
    template_only: bool,
) -> Result<Option<JsonValue>, Error> {
    let slots = data.input.and_then(|map| map.get("path"));
    let mut old = analysis::template_names(data.path);
    let mut new = analysis::template_names(path);
    let mut renamed: BTreeMap<&str, JsonRef<'_>> = BTreeMap::new();
    if template_only && slots.is_none() {
        return Ok(None);
    }
    if !template_only {
        // A route move can reorder or add variables. Preserve each surviving name
        // first. Only pair renamed variables when the remaining positions correspond.
        let new_names: BTreeSet<_> = new.iter().copied().collect();
        let unchanged: BTreeSet<_> = old
            .iter()
            .copied()
            .filter(|name| new_names.contains(name))
            .collect();
        for &name in &unchanged {
            if let Some(slot) = slots.and_then(|s| s.get(name)) {
                renamed.insert(name, slot);
            }
        }
        old.retain(|name| !unchanged.contains(name));
        new.retain(|name| !unchanged.contains(name));
        if old.len() != new.len() && !old.is_empty() && !new.is_empty() {
            return Ok(None);
        }
    }
    for (before, after) in old.iter().zip(new) {
        let Some(slot) = slots.and_then(|s| s.get(before)) else {
            return Ok(None);
        };
        if let Some(previous) = renamed.insert(after, slot)
            && previous.to_owned().semantic_eq(&slot.to_owned()) != Some(true)
        {
            return Ok(None);
        }
    }
    let mut edits = vec![
        Edit::set(&["path"], JsonValue::string(path).map_err(limit)?),
        Edit::set(&["method"], JsonValue::string(method).map_err(limit)?),
    ];
    for slot in slots.and_then(|s| s.members()).into_iter().flatten() {
        let name = slot.name.as_str().expect("valid slot name");
        if !renamed.contains_key(name) {
            edits.push(Edit::remove(&["input", "path", name]));
        }
    }
    for (name, slot) in renamed {
        edits.push(Edit::set(&["input", "path", name], slot.to_owned()));
    }
    let edited = Document::from_json(raw.clone())
        .edit(&edits)
        .map_err(limit)?;
    Ok(Some(edited.value().clone()))
}

/// Even a previously generated input member can be lost in a rename. For example,
/// path_id supplying {path_id} also looks generated for {id}, where pull would write id.
pub(super) fn replaces_path_member(repaired: JsonRef<'_>, written: JsonRef<'_>) -> bool {
    let Some(mut slots) = repaired.get("path").and_then(|p| p.members()) else {
        return false;
    };
    let path = written.get("path");
    slots.any(|slot| {
        let projected = slot
            .name
            .as_str()
            .and_then(|name| path?.get(name)?.as_str());
        slot.value
            .as_str()
            .is_some_and(|member| projected != Some(member))
    })
}

/// The old and proposed targets, and the caller's members a template rename keeps.
pub(super) fn move_message(
    old: JsonRef<'_>,
    new: JsonRef<'_>,
    identity: Identity,
) -> Option<String> {
    let (from, to) = (old.get("path")?.as_str()?, new.get("path")?.as_str()?);
    let (was, now) = (old.get("method")?.as_str()?, new.get("method")?.as_str()?);
    let mut message = match identity {
        Identity::Exact => return None,
        Identity::OperationId => format!(
            "The source operation moved from {} {from} to {} {to}.",
            was.to_ascii_uppercase(),
            now.to_ascii_uppercase()
        ),
        Identity::Template => format!(
            "The source renamed this operation's path parameters. {} {from} is now {} {to}.",
            was.to_ascii_uppercase(),
            now.to_ascii_uppercase()
        ),
    };
    fn member<'a>(slots: Option<JsonRef<'a>>, name: &str) -> Option<&'a str> {
        slots?.get(name)?.as_str()
    }
    let before = old.get("input").and_then(|m| m.get("path"));
    let after = new.get("input").and_then(|m| m.get("path"));
    let mut kept = Vec::new();
    for (left, right) in analysis::template_names(from)
        .into_iter()
        .zip(analysis::template_names(to))
    {
        if left != right
            && let Some(name) = member(before, left)
            && member(after, right) == Some(name)
            && !kept.iter().any(|n| n == name)
        {
            kept.push(name.to_owned());
        }
    }
    if !kept.is_empty() {
        message.push_str(&format!(
            " The path member map keeps the input member{} {}.",
            if kept.len() == 1 { "" } else { "s" },
            super::listed(&kept)
        ));
    }
    Some(message)
}
