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
    write: bool,
}
impl Choice {
    pub fn read(formats: ArrayFormats, schema: Option<&Value>) -> Option<Self> {
        if formats.formats.is_empty() {
            return None;
        }
        let collection = schema.is_some_and(|s| {
            s.get("type")
                .is_some_and(|t| matches!(t.as_str(), Some("array" | "object")))
                || s.get("properties").is_some()
                || s.get("items").is_some()
        });
        Some(Self {
            formats,
            write: formats.required || collection,
        })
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
    held: Option<JsonRef<'_>>,
    notes: &mut Vec<(&'static str, String, Option<Remedy>)>,
) -> Option<crate::projection::J> {
    use crate::projection::J;
    let mut locations = Vec::new();
    for (at, entries) in profile.formats(media) {
        let mut fields = Vec::new();
        for (field, choice) in entries {
            let chosen = get(held, at, field)
                .filter(|f| choice.formats.formats.contains(f))
                .or_else(|| choice.write.then_some(choice.formats.formats[0]));
            if let Some(chosen) = chosen {
                let forms = choice
                    .formats
                    .formats
                    .iter()
                    .map(|f| name(*f))
                    .collect::<Vec<_>>()
                    .join(", ");
                let example = match chosen {
                    ArrayFormat::Brackets => format!("{field}[]=a&{field}[]=b"),
                    ArrayFormat::Indices => format!("{field}[0]=a&{field}[1]=b"),
                    ArrayFormat::Repeat => format!("{field}=a&{field}=b"),
                    ArrayFormat::Comma => format!("{field}=a,b"),
                };
                let message = format!(
                    "For the {at} field {}, pull chose {} for undefined shapes. For scalar items the pairs are {example} before encoding. Available forms are {forms} (OA31-059).",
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
