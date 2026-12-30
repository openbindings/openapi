//! From the places of a request back to the operation's own input.
use crate::{At, Refused, decode::input, text::object};
use openbindings::{JsonKind, JsonValue};
use std::collections::BTreeMap;

/// What a value has to be that a binding puts into a request by itself.
pub(super) enum Must {
    /// This constant.
    Be(JsonValue),
    /// What the member of this name has at its first place, which a refusal names.
    Agree { member: String, first: String },
}

/// A value of the request that is no member of the input under its own name.
pub(super) struct Made {
    /// The name that it is read under.
    pub member: String,
    pub at: At,
    /// The place, as a refusal names it.
    pub place: String,
    pub must: Must,
}

/// An input that is a native request: an object for each place (OA31-053).
#[derive(Default)]
pub(super) struct Native {
    /// The group and the name of each member. The body has a group of its own and no name.
    pub names: BTreeMap<String, (String, Option<String>)>,
    /// Groups that every input has.
    pub required: Vec<String>,
}

#[derive(Default)]
pub(super) struct Back {
    pub made: Vec<Made>,
    pub native: Option<Native>,
}

/// Whether a parameter with this value is sent as nothing (OA31-055, OA31-061).
pub(super) fn blank(value: &JsonValue) -> bool {
    let view = value.view();
    match value.kind() {
        JsonKind::Null => true,
        JsonKind::Array => view.elements().is_some_and(|mut it| it.next().is_none()),
        JsonKind::Object => view.members().is_some_and(|mut it| it.next().is_none()),
        _ => false,
    }
}

impl Back {
    /// `given` says that the request has something that stands for an input, though it can be
    /// an empty object.
    pub fn read(
        &self,
        value: Option<JsonValue>,
        given: bool,
    ) -> Result<Option<JsonValue>, Refused> {
        if self.made.is_empty() && self.native.is_none() {
            return Ok(value);
        }
        let mut members = BTreeMap::new();
        for member in value.iter().filter_map(|it| it.view().members()).flatten() {
            if let Some(name) = member.name.as_str() {
                members.insert(name.into_owned(), member.value.to_owned());
            }
        }
        for made in &self.made {
            let no = |why: &str| Err(Refused::new(made.at, format!("{} {why}", made.place)));
            let found = members.remove(&made.member);
            match (&made.must, found) {
                (Must::Be(constant), found) => {
                    if found.and_then(|it| it.semantic_eq(constant)) != Some(true) {
                        return no("is not the one value that callers send there");
                    }
                }
                (
                    Must::Agree {
                        member,
                        first: place,
                    },
                    found,
                ) => {
                    let first = members.get(member);
                    let agrees = match (first, &found) {
                        (Some(a), Some(b)) => a.semantic_eq(b) == Some(true),
                        // A parameter says these by saying nothing, and a body says them.
                        (Some(one), None) | (None, Some(one)) => blank(one),
                        (None, None) => true,
                    };
                    if !agrees {
                        return no(&format!("does not agree with {place}"));
                    }
                    if first.is_none()
                        && let Some(found) = found
                    {
                        members.insert(member.clone(), found);
                    }
                }
            }
        }
        let text = |value: JsonValue| value.text().into_owned();
        let mut members: Vec<_> = members.into_iter().map(|(k, v)| (k, text(v))).collect();
        let mut given = given || !members.is_empty();
        if let Some(native) = &self.native {
            let mut groups: BTreeMap<&str, Vec<(String, String)>> = native
                .required
                .iter()
                .map(|group| (&**group, vec![]))
                .collect();
            let mut whole = Vec::new();
            for (member, text) in members {
                match native.names.get(&member) {
                    Some((group, Some(name))) => {
                        groups.entry(group).or_default().push((name.clone(), text))
                    }
                    Some((group, None)) => whole.push((group.clone(), text)),
                    None => {}
                }
            }
            let groups = groups.into_iter();
            whole.extend(groups.map(|(name, members)| (name.to_owned(), object(&members))));
            members = whole;
            given |= !members.is_empty();
        }
        if !given {
            return Ok(None);
        }
        input(&members).map(Some)
    }
}
