//! The target named by an existing binding and its positional path-slot correspondence.
use super::{CancellationToken, Error, Projection, PullRequest, analysis, check, limit};
use crate::binding::BindingData;
use openbindings::{Binding, Document, Edit, JsonRef, JsonValue};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Default)]
pub(super) struct Matches {
    pub bindings: Vec<(Binding, Bound)>,
    pub bound: BTreeSet<usize>,
}

#[derive(Clone)]
pub(super) enum Bound {
    Unrecognized,
    Absent,
    Unread(Box<crate::needs::Needs>),
    Target(usize, Identity),
}

#[derive(Clone, Copy)]
pub(super) enum Identity {
    Exact,
    Template,
    OperationId,
}

/// Reserve exact and template matches first. An operationId can claim only a
/// remaining target whose offer would use the absent binding's own key.
///
/// The claim also needs a projection, or an omission the binding's own data decides.
/// A form omission with authored part media is one. A Swagger body that only the
/// binding's media can elect is another: its omission says no election was made, not
/// that the target is someone else's. Judgment then reports the missing or undeclared
/// election at `/media` and proposes nothing, and an election the target declares is
/// projected and judged as a move. No other omission is evidence of the same target.
pub(super) fn match_bindings(
    request: &PullRequest,
    key_prefix: &str,
    prepared: &analysis::Prepared,
    projections: &[Option<Result<Projection, crate::projection::Omission>>],
    control: &CancellationToken,
) -> Result<Matches, Error> {
    let mut matches = Matches::default();
    let templates = templates(prepared);
    for binding in request
        .interface()
        .bindings()
        .into_iter()
        .flatten()
        .filter(|b| b.source_key() == request.source())
    {
        check(control)?;
        let target = find(prepared, &templates, &binding);
        if let Bound::Target(index, _) = target {
            matches.bound.insert(index);
        }
        matches.bindings.push((binding, target));
    }
    let mut moved = BTreeMap::new();
    let suffix = format!(".{}", request.source());
    for (binding, target) in &mut matches.bindings {
        if matches!(target, Bound::Absent)
            && let Some(id) = binding
                .key()
                .strip_suffix(&suffix)
                .and_then(|key| key.strip_prefix(key_prefix))
        {
            moved.insert(
                id,
                (
                    target,
                    binding.data().is_some_and(|d| d.get("partMedia").is_some()),
                ),
            );
        }
    }
    if !moved.is_empty() {
        for (index, unit) in prepared.units.iter().enumerate() {
            check(control)?;
            if !matches.bound.contains(&index)
                && unit.key_note.is_none()
                && let Some(id) = unit.key.as_deref()
                && let Some((target, has_parts)) = moved.get_mut(id)
                && (matches!(projections[index], Some(Ok(_)))
                    || *has_parts
                        && matches!(
                            projections[index],
                            Some(Err(crate::projection::Omission {
                                code: super::FORM_CONTENT_TYPE,
                                ..
                            }))
                        )
                    || matches!(
                        projections[index],
                        Some(Err(crate::projection::Omission {
                            code: "request-media-unchosen",
                            ..
                        }))
                    ) && unit.pull_profile().ok().is_some_and(|profile| {
                        profile.form.is_some()
                            || profile.body.as_ref().is_some_and(|body| {
                                body.wildcard_unelected()
                                    || prepared.kind == crate::Kind::Swagger20
                                        && body.needs_election()
                            })
                    }))
                && unit.operation.id().as_deref() == Some(id)
            {
                **target = Bound::Target(index, Identity::OperationId);
                matches.bound.insert(index);
            }
        }
    }
    Ok(matches)
}

type Templates<'a> = BTreeMap<(String, &'a str, bool), usize>;

fn templates(prepared: &analysis::Prepared) -> Templates<'_> {
    prepared
        .units
        .iter()
        .enumerate()
        .filter_map(|(index, unit)| {
            let (path, method) = unit.target();
            // Exact keys always match. A removed key has a positional successor
            // only when the shared hierarchy identifies one path.
            (path.contains('{') && unit.conflicting_paths.is_none()).then(|| {
                (
                    (analysis::hierarchy(path), method, unit.additional()),
                    index,
                )
            })
        })
        .collect()
}

fn find(prepared: &analysis::Prepared, templates: &Templates<'_>, binding: &Binding) -> Bound {
    let Some(data) = binding.data() else {
        return Bound::Unrecognized;
    };
    let field = |name| data.get(name).and_then(|v| v.as_str());
    let (Some(path), Some(method)) = (
        field("path"),
        field("method").or_else(|| field("additionalMethod")),
    ) else {
        return Bound::Unrecognized;
    };
    let (path, method) = (&*path, &*method);
    let additional = field("additionalMethod").is_some();
    if let Some((index, _)) = prepared.selected_unit(path, method, additional) {
        Bound::Target(index, Identity::Exact)
    } else if let Some(needs) = prepared.unread_target(path, method, additional) {
        Bound::Unread(Box::new(needs))
    } else if path.contains('{') {
        let template = analysis::hierarchy(path);
        if let Some(&index) = templates.get(&(template.clone(), method, additional)) {
            Bound::Target(index, Identity::Template)
        // Any path it may have moved to that cannot be read leaves its target unknown.
        } else if let Some(needs) = prepared.path_templates.get(&template).and_then(|keys| {
            keys.iter()
                .filter(|key| prepared.selected_unit(key, method, additional).is_none())
                .find_map(|key| prepared.unread_target(key, method, additional))
        }) {
            Bound::Unread(Box::new(needs))
        } else {
            Bound::Absent
        }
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
    additional: bool,
    template_only: bool,
) -> Result<Option<JsonValue>, Error> {
    let slots = data.input.and_then(|map| map.get("path"));
    let mut old = analysis::template_names(&data.path);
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
        Edit::set(
            &[if additional {
                "additionalMethod"
            } else {
                "method"
            }],
            JsonValue::string(method).map_err(limit)?,
        ),
    ];
    if additional != data.additional {
        edits.push(Edit::remove(&[if data.additional {
            "additionalMethod"
        } else {
            "method"
        }]));
    }
    for slot in slots.and_then(|s| s.members()).into_iter().flatten() {
        let name = slot.name.as_str().expect("valid slot name");
        if !renamed.contains_key(&*name) {
            edits.push(Edit::remove(&["input", "path", &*name]));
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
            .and_then(|name| path?.get(&name)?.as_str());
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
    let method = |v: JsonRef<'_>| {
        v.get("additionalMethod")
            .and_then(|m| m.as_str())
            .map(Cow::into_owned)
            .or_else(|| Some(v.get("method")?.as_str()?.to_ascii_uppercase()))
    };
    let (was, now) = (method(old)?, method(new)?);
    let mut message = match identity {
        Identity::Exact => return None,
        Identity::OperationId => format!(
            "The source operation moved from {} {from} to {} {to}.",
            was, now
        ),
        Identity::Template => format!(
            "The source renamed this operation's path parameters: {} {from} is now {} {to}.",
            was, now
        ),
    };
    fn member<'a>(slots: Option<JsonRef<'a>>, name: &str) -> Option<Cow<'a, str>> {
        slots?.get(name)?.as_str()
    }
    let before = old.get("input").and_then(|m| m.get("path"));
    let after = new.get("input").and_then(|m| m.get("path"));
    let mut kept = Vec::new();
    for (left, right) in analysis::template_names(&from)
        .into_iter()
        .zip(analysis::template_names(&to))
    {
        if left != right
            && let Some(name) = member(before, left)
            && member(after, right).as_deref() == Some(&*name)
            && !kept.iter().any(|n| n == &*name)
        {
            kept.push(name.into_owned());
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
