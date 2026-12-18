//! The invoking host checks the operation contract before entering the adapter (OA31-044).
use openbindings::{Binding, ExternalSchemas, PreparationLimits};
use std::{collections::HashSet, sync::atomic::AtomicBool};

pub fn unplaced(binding: &Binding) -> Option<String> {
    let data = binding.data()?;
    let places = openbindings_openapi::input_members(data.view())?;
    if places.rest {
        return None;
    }
    let schema = binding.operation().input()?;
    let root = schema.json();
    let direct = |value: &openbindings::JsonValue| {
        let properties = value
            .get("properties")
            .and_then(|v| v.members())
            .into_iter()
            .flatten()
            .filter_map(|m| m.name.as_str());
        let required = value
            .get("required")
            .and_then(|v| v.elements())
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str());
        properties
            .chain(required)
            .find(|n| !places.names.contains(&**n))
            .map(std::borrow::Cow::into_owned)
    };
    let name = direct(&root);
    if name.is_some()
        || ["$ref", "anyOf", "allOf", "oneOf"]
            .iter()
            .all(|k| root.get(k).is_none())
    {
        return name;
    }
    let environment = schema
        .environment(
            &ExternalSchemas::default(),
            &PreparationLimits::default(),
            &AtomicBool::new(false),
        )
        .ok()?;
    let mut pending = vec![environment.root()];
    let mut visited = HashSet::new();
    while let Some(node) = pending.pop() {
        if !visited.insert((
            node.origin().retrieval_uri.clone(),
            node.pointer().to_string(),
        )) {
            continue;
        }
        let value = node.value();
        if let Some(name) = direct(&value) {
            return Some(name);
        }
        if let Some(reference) = value.get("$ref").and_then(|v| v.as_str())
            && let Ok(target) = environment.resolve(&node, &reference)
        {
            pending.push(target.schema);
        }
        for key in ["allOf", "anyOf", "oneOf"] {
            for (i, _) in value
                .get(key)
                .and_then(|v| v.elements())
                .into_iter()
                .flatten()
                .enumerate()
            {
                if let Ok(child) = node.subschema(&[key, &i.to_string()]) {
                    pending.push(child);
                }
            }
        }
    }
    None
}
