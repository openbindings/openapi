//! Request content that is a sequence of items under the 3.2 kind (OA32-041). Its value is one
//! array, and each item is framed as the media type says.
use crate::{
    Message,
    content::{ValueProblem, charset, past},
    form::compact,
    media::{self, Media},
    request::{SURROGATE, numeral, unwritten},
};
use dynamic_openapi_client::Limits;
use openbindings::{JsonKind, JsonRef};

/// How the items of a sequence stand apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Framing {
    /// JSON Lines and NDJSON: a line feed after each JSON text.
    Lines,
    /// A JSON text sequence: a record separator before each JSON text and a line feed after it.
    Texts,
    /// An event stream: the lines of each event, then a blank line.
    Events,
}
impl Framing {
    /// The framing of a concrete media type, or `None` for one that the kind does not frame.
    pub fn of(media: &Media) -> Option<Self> {
        if media::event_stream(media) {
            Some(Self::Events)
        } else if media::json_sequence(media) {
            Some(Self::Texts)
        } else {
            media::sequence_array(media).then_some(Self::Lines)
        }
    }
}

/// The members of an event object, in the order in which their lines are written.
const MEMBERS: [&str; 4] = ["event", "data", "id", "retry"];

/// The content of the array `value`, at most `remaining` bytes of what `limit` allows, or why
/// it cannot be sent. `label` is the `charset` that the media type names, if any (OA31-074).
pub(crate) fn write(
    value: JsonRef<'_>,
    framing: Framing,
    label: Option<&str>,
    limits: &Limits,
    remaining: usize,
    limit: (&'static str, usize),
) -> Result<String, ValueProblem> {
    let items = value
        .elements()
        .ok_or("a sequence of items is sent from an array, and it is not one (OA32-041)")?;
    let mut text = String::new();
    for (index, item) in items.enumerate() {
        let written = match framing {
            Framing::Events => event(item, limits, &mut text),
            Framing::Lines | Framing::Texts => {
                if framing == Framing::Texts {
                    text.push('\u{1e}');
                }
                let left = remaining.saturating_sub(text.len());
                compact(item, limits.number_conversion_chars, limits.depth, left)
                    .map(|json| {
                        text.push_str(&json);
                        text.push('\n');
                    })
                    .map_err(|stopped| unwritten(stopped, limits, limit))
            }
        };
        written.map_err(|why| ValueProblem {
            message: message!("its item {} cannot be sent: {}", index, why.message),
            ..why
        })?;
        if text.len() > remaining {
            return Err(past(limit.0, limit.1));
        }
    }
    match charset(label, text.is_ascii(), true) {
        Some(why) => Err(why),
        None => Ok(text),
    }
}

/// One event, unless a reader would not give back what was supplied (OA32-037, OA32-038).
fn event(item: JsonRef<'_>, limits: &Limits, out: &mut String) -> Result<(), ValueProblem> {
    let members = item.members().ok_or("an event is an object (OA32-038)")?;
    let mut given = [None; MEMBERS.len()];
    for member in members {
        let name = member.name.as_str().ok_or(SURROGATE)?;
        let Some(at) = MEMBERS.iter().position(|known| *known == name) else {
            return Err(message!(
                "an event has the members event, data, id and retry, and no {:?} (OA32-038)",
                name
            )
            .into());
        };
        given[at] = Some(member.value);
    }
    if given[1].is_none() {
        return Err("an event without data is given to no reader (OA32-038)".into());
    }
    for (name, value) in MEMBERS.into_iter().zip(given) {
        let Some(value) = value else { continue };
        if name == "retry" {
            let digits = match value.as_number() {
                Some(number) => number
                    .canonical_text(limits.number_conversion_chars)
                    .ok_or_else(|| numeral(limits))?,
                None => Default::default(),
            };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err("an event's retry is an integer of 0 or more (OA32-038)".into());
            }
            line(out, name, &digits);
            continue;
        }
        let said = |why: &'static str| {
            message!("an event's {} {}", Message::from(name), Message::from(why))
        };
        if value.kind() != JsonKind::String {
            return Err(said("is a string (OA32-038)").into());
        }
        let text = value.as_str().ok_or(SURROGATE)?;
        if text.contains('\r') {
            return Err(said("cannot hold a CR, which ends a line (OA32-041)").into());
        }
        if name == "data" {
            text.split('\n').for_each(|part| line(out, name, part));
            continue;
        }
        if text.contains('\n') {
            return Err(said("cannot hold a LF, which ends a line (OA32-041)").into());
        }
        if name == "id" && text.contains('\0') {
            return Err(
                said("cannot hold U+0000, for which a reader ignores it (OA32-037)").into(),
            );
        }
        line(out, name, &text);
    }
    out.push('\n');
    Ok(())
}

fn line(out: &mut String, name: &str, value: &str) {
    for part in [name, ": ", value, "\n"] {
        out.push_str(part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_stop_past_the_bytes_that_remain() {
        let events = openbindings::JsonValue::parse(r#"[{"data":"a"}]"#).unwrap();
        let write = |remaining| {
            let limit = ("limits.body_bytes", remaining);
            let limits = Limits::default();
            write(
                events.view(),
                Framing::Events,
                None,
                &limits,
                remaining,
                limit,
            )
        };
        assert_eq!(write(9).ok().as_deref(), Some("data: a\n\n"));
        assert!(write(8).is_err());
    }
}
