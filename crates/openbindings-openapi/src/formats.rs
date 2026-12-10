//! Binding choices for style-serialized query parameters and form members (OA31-059).
use crate::{
    Message, Remedy, analysis::Profile, binding::BindingData, request::pointer_token, stop::quoted,
};
use dynamic_openapi_client::{ArrayFormat, ArrayFormats, exact::Value};
use openbindings::JsonRef;
use std::collections::BTreeMap;

pub(crate) fn parse(value: &str) -> Option<ArrayFormat> {
    Some(match value {
        "brackets" => ArrayFormat::Brackets,
        "indices" => ArrayFormat::Indices,
        "repeat" => ArrayFormat::Repeat,
        "comma" => ArrayFormat::Comma,
        _ => return None,
    })
}

fn name(format: ArrayFormat) -> &'static str {
    match format {
        ArrayFormat::Brackets => "brackets",
        ArrayFormat::Indices => "indices",
        ArrayFormat::Repeat => "repeat",
        ArrayFormat::Comma => "comma",
    }
}

pub(crate) type Choices = BTreeMap<String, Choice>;
pub(crate) struct Choice {
    formats: ArrayFormats,
    example: Option<Value>,
    limit: usize,
}
/// Reuse the two fixed samples for all the parameters of one operation.
#[derive(Default)]
pub(crate) struct Examples {
    flat: Option<Value>,
    nested: Option<Value>,
}

impl Examples {
    fn array(&mut self, nested: bool, limits: &dynamic_openapi_client::Limits) -> Option<Value> {
        let (slot, text) = if nested {
            (&mut self.nested, r#"[["a","b"]]"#)
        } else {
            (&mut self.flat, r#"["a","b"]"#)
        };
        if slot.is_none() {
            *slot = Value::parse(text, limits.clone()).ok();
        }
        slot.clone()
    }

    fn sample(
        &mut self,
        schema: Option<&Value>,
        document: &dynamic_openapi_client::Document,
        limits: &dynamic_openapi_client::Limits,
    ) -> Option<Value> {
        let is = |v: &Value, ty: &str| v.get("type").is_some_and(|t| t.as_str() == Some(ty));
        let mut pending: Vec<_> = schema.into_iter().cloned().collect();
        let mut seen = std::collections::BTreeSet::new();
        let mut remaining = limits.schema_fact_work;
        let mut object = false;
        while let Some(root) = pending.pop() {
            remaining = remaining.checked_sub(1)?;
            if let Some(items) = root.get("items") {
                if items.get("items").is_some() || is(&items, "array") {
                    return self.array(true, limits);
                }
                if items.get("properties").is_some() || is(&items, "object") {
                    let properties = items.get("properties");
                    let key = properties
                        .as_ref()
                        .and_then(|v| v.members()?.next())
                        .map_or("item", |(key, _)| key);
                    return Value::from_serializable(
                        &serde_json_compat::json!([{(key):"a"}]),
                        limits.clone(),
                    )
                    .ok();
                }
            }
            if let Some(properties) = root.get("properties") {
                object = true;
                for (name, field) in properties.members()? {
                    remaining = remaining.checked_sub(1)?;
                    if field.get("items").is_some() || is(&field, "array") {
                        return Value::from_serializable(
                            &serde_json_compat::json!({(name):["a","b"]}),
                            limits.clone(),
                        )
                        .ok();
                    }
                }
            }
            object |= is(&root, "object");
            if root.get("$ref").is_some()
                && seen.insert((root.source_context().id, root.location().start))
                && let Some(target) = document
                    .resources()
                    .find(|r| r.root().source_context().id == root.source_context().id)
                    .and_then(|r| r.schema_at(&root.location().pointer).ok())
                    .and_then(|s| s.references().ok()?.next()?.resolve_static().ok())
            {
                pending.push(target.target().authored());
            }
            for keyword in ["allOf", "anyOf", "oneOf"] {
                if let Some(group) = root.get(keyword)
                    && let Some(parts) = group.elements()
                {
                    if parts.len() > remaining.saturating_sub(pending.len()) {
                        return None;
                    }
                    pending.extend(parts);
                }
            }
        }
        if object {
            Value::parse(r#"{"item":["a","b"]}"#, limits.clone()).ok()
        } else {
            self.array(false, limits)
        }
    }
}
impl Choice {
    pub fn read(
        formats: ArrayFormats,
        schema: Option<&Value>,
        document: &dynamic_openapi_client::Document,
        limits: &dynamic_openapi_client::Limits,
        examples: &mut Examples,
    ) -> Option<Self> {
        if formats.formats.is_empty() && !formats.item_unrepresentable {
            return None;
        }
        let example = if formats.item_unrepresentable {
            None
        } else {
            examples.sample(schema, document, limits)
        };
        Some(Self {
            formats,
            example,
            limit: limits.form_metadata_bytes,
        })
    }

    fn pairs(&self, field: &str, chosen: ArrayFormat) -> Option<String> {
        use dynamic_openapi_client::PairEvent;
        let mut pairs = String::new();
        self.formats
            .visit_pairs(field, self.example.as_ref()?, chosen, self.limit, |event| {
                match event {
                    PairEvent::Start(name, key) => {
                        if !pairs.is_empty() {
                            pairs.push('&');
                        }
                        pairs.push_str(name);
                        if let Some(key) = key {
                            pairs.push('[');
                            pairs.push_str(key);
                            pairs.push(']');
                        }
                        pairs.push('=');
                    }
                    PairEvent::Text(text, _) | PairEvent::Delimiter(text) => pairs.push_str(text),
                    PairEvent::End => (),
                }
                Ok(())
            })
            .ok()?;
        Some(pairs)
    }
}

pub(crate) fn get(data: Option<JsonRef<'_>>, location: &str, field: &str) -> Option<ArrayFormat> {
    parse(data?.get(location)?.get(field)?.as_str()?)
}

impl Profile {
    pub fn formats(&self, media: Option<&str>) -> impl Iterator<Item = (&'static str, &Choices)> {
        [
            ("query", Some(&self.query_formats)),
            ("querystring", Some(&self.whole_query_formats)),
            ("body", self.body.as_ref().and_then(|b| b.formats(media))),
        ]
        .into_iter()
        .filter_map(|(location, choices)| Some((location, choices?)))
    }
}

pub(crate) fn problem(data: &BindingData<'_>, profile: &Profile) -> Option<(Message, Remedy)> {
    for location in data
        .array_format
        .and_then(|v| v.members())
        .into_iter()
        .flatten()
    {
        let at = location.name.as_str()?;
        let choices = profile
            .formats(data.media)
            .find(|(key, _)| *key == at)
            .map(|(_, choices)| choices);
        for entry in location.value.members()? {
            let field = entry.name.as_str()?;
            let format = parse(entry.value.as_str()?)?;
            if !choices
                .and_then(|c| c.get(field))
                .is_some_and(|c| c.formats.formats.contains(&format))
            {
                return Some((
                    Message::from("The arrayFormat choice for the ")
                        .value(at)
                        .fixed(" field ")
                        .value(quoted(field))
                        .fixed(" cannot carry its declared style and shapes (OA31-059)."),
                    Remedy::binding_data(format!("/arrayFormat/{at}/{}", pointer_token(field))),
                ));
            }
        }
    }
    for (at, choices) in profile.formats(data.media) {
        for (field, c) in choices {
            if c.formats.required && get(data.array_format, at, field).is_none() {
                return Some(missing(at, field, c.formats.formats[0]));
            }
        }
    }
    None
}

pub(crate) fn missing(at: &str, field: &str, format: ArrayFormat) -> (Message, Remedy) {
    let choice = serde_json_compat::json!({at: {field: name(format)}});
    (
        Message::from("To serialize the ")
            .value(at)
            .fixed(" field ")
            .value(quoted(field))
            .fixed(", add ")
            .value(format!(r#""arrayFormat": {choice}"#))
            .fixed(" to the binding data (OA31-059)."),
        Remedy::binding_data(format!("/arrayFormat/{at}/{}", pointer_token(field))).stated(),
    )
}

pub(crate) fn proposed(
    profile: &Profile,
    media: Option<&str>,
    held: Option<&BindingData<'_>>,
    notes: &mut Vec<(&'static str, String, Option<Remedy>)>,
) -> Option<crate::projection::J> {
    use crate::projection::J;
    let mut locations = Vec::new();
    for (at, entries) in profile.formats(media) {
        let mut fields = Vec::new();
        for (field, choice) in entries {
            if choice.formats.item_unrepresentable {
                notes.push(("form-item-not-sendable", format!("The {at} field {} has a declared array item that no form can write as one pair with the original name (OA32-030). Omit the field to send the other members.", quoted(field)), None));
                continue;
            }
            let chosen = get(held.and_then(|b| b.array_format), at, field)
                .filter(|f| choice.formats.formats.contains(f))
                .or_else(|| {
                    (choice.formats.required || held.is_none() && choice.formats.collection)
                        .then_some(choice.formats.formats[0])
                });
            if let Some(chosen) = chosen {
                let forms = choice
                    .formats
                    .formats
                    .iter()
                    .map(|f| name(*f))
                    .collect::<Vec<_>>()
                    .join(", ");
                let example = choice
                    .pairs(field, chosen)
                    .map(|pairs| format!(" The example pairs are {pairs} before encoding."))
                    .unwrap_or_default();
                let message = format!(
                    "For the {at} field {}, pull chose {} for undefined shapes.{example} Available forms are {forms} (OA31-059).",
                    quoted(field),
                    name(chosen)
                );
                notes.push((
                    "array-format-chosen",
                    message,
                    Some(
                        Remedy::binding_data(format!("/arrayFormat/{at}/{}", pointer_token(field)))
                            .stated(),
                    ),
                ));
                fields.push((field.clone(), J::Str(name(chosen).into())));
            }
        }
        if !fields.is_empty() {
            locations.push((at.into(), J::Obj(fields)));
        }
    }
    (!locations.is_empty()).then_some(J::Obj(locations))
}
