//! Binding choices for style-serialized query parameters and form members (OA31-059).
use crate::{Message, Remedy, analysis::Profile, binding::BindingData, request::pointer_token};
use dynamic_openapi_client::{ArrayFormat, ArrayFormats};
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
}
impl Choice {
    pub fn read(formats: ArrayFormats) -> Option<Self> {
        (!formats.formats.is_empty() || formats.item_unrepresentable).then_some(Self { formats })
    }
}

pub(crate) fn get(data: Option<JsonRef<'_>>, location: &str, field: &str) -> Option<ArrayFormat> {
    parse(&data?.get(location)?.get(field)?.as_str()?)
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
        let at: &str = &location.name.as_str()?;
        let choices = profile
            .formats(data.media.as_deref())
            .find(|(key, _)| *key == at)
            .map(|(_, choices)| choices);
        for entry in location.value.members()? {
            let field: &str = &entry.name.as_str()?;
            let format = parse(&entry.value.as_str()?)?;
            if !choices
                .and_then(|c| c.get(field))
                .is_some_and(|c| c.formats.formats.contains(&format))
            {
                return Some((
                    message!(
                        "The binding's arrayFormat for the {} field {:?} cannot write its declared shapes (OA31-059).",
                        Message::word(at),
                        field
                    ),
                    Remedy::binding_data(format!("/arrayFormat/{at}/{}", pointer_token(field))),
                ));
            }
        }
    }
    for (at, choices) in profile.formats(data.media.as_deref()) {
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
        message!(
            "The {} field {:?} needs {} in the binding data (OA31-059).",
            Message::word(at),
            field,
            format!(r#""arrayFormat": {choice}"#)
        ),
        Remedy::binding_data(format!("/arrayFormat/{at}/{}", pointer_token(field))).stated(),
    )
}

pub(crate) fn proposed(
    profile: &Profile,
    media: Option<&str>,
    held: Option<&BindingData<'_>>,
    offered: impl Fn(&str, &str) -> bool,
    notes: &mut Vec<(&'static str, String, Option<Remedy>)>,
) -> Option<crate::projection::J> {
    use crate::projection::J;
    let mut locations = Vec::new();
    for (at, entries) in profile.formats(media) {
        let mut fields = Vec::new();
        for (field, choice) in entries {
            if !offered(at, field) {
                continue;
            }
            if choice.formats.item_unrepresentable {
                notes.push(("form-item-not-sendable", message!("The {} field {:?} has a declared array item that no form can write as one pair (OA32-030).", Message::word(at), field).into(), None));
                continue;
            }
            let chosen = get(held.and_then(|b| b.array_format), at, field)
                .filter(|f| choice.formats.formats.contains(f))
                .or_else(|| {
                    (choice.formats.required || held.is_none() && choice.formats.collection)
                        .then_some(choice.formats.formats[0])
                });
            if let Some(chosen) = chosen {
                let others = choice.formats.formats.iter().filter(|f| **f != chosen);
                let others = Message::join(others.map(|f| name(*f).into()), ", ");
                let message = message!(
                    "Pull chose the array format {} for the {} field {:?} (OA31-059).{}",
                    Message::from(name(chosen)),
                    Message::word(at),
                    field,
                    if others.is_empty() {
                        others
                    } else {
                        message!(" The binding's arrayFormat can also choose {}.", others)
                    }
                );
                notes.push((
                    "array-format-chosen",
                    message.into(),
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
