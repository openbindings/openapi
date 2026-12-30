//! The answers that callers are told of.
use super::{Edition, Half, Writer, content, representation};
use crate::{
    Exposed, Representation,
    place::{Body, Carries, Form, Stream},
    schemas::token,
};
use serde_json::{Map, Value, json};

/// What one representation says beside its media type.
const VALUE: &str = "The operation's value";
const EACH: &str =
    "Each value of the operation as it comes. An answer that is cut off is a failure";
const SIGNATURE: &str = "From the response bytes, remove exactly one leading UTF-8 signature if present. Keep every subsequent U+FEFF.";

impl Writer<'_> {
    /// Every answer that this package or the host can give here.
    pub(super) fn responses(&mut self, one: &Exposed) -> Value {
        let (place, mut all) = (&one.place, json!({}));
        let output = self.schema(
            &format!("/operations/{}/output", token(&one.key)),
            &format!("{}: the output", one.key),
        );
        if self.edition == Edition::V31 && one.several() && output.is_some() {
            // OpenAPI 3.1 has no word for the schema of one of them.
            let also = match place.negotiates() {
                true => " for the representation with several values",
                false => "",
            };
            self.notes.push(format!(
                "{}: what each value is stands in the OBI and not in the OpenAPI document{also}",
                one.key
            ));
        }
        if !self.at.own_reading {
            for (status, refusal) in place.refusals(one.body != Body::Nothing) {
                all[status.to_string()] = refusal;
            }
        } else if place.negotiates() && !place.declares(406) {
            self.notes.push(format!(
                "{}: a request whose Accept field takes none of the representations is not described. State 406 with Place::fails",
                one.key
            ));
        }
        for (key, response) in &place.fails {
            all[key] = self.failure(response);
        }
        for status in &place.outcomes {
            all[status.to_string()] = json!({"description": "A value of the operation", "content": {"application/json": content(output.clone())}});
        }
        if !one.several() && !one.full {
            all[place.empty.to_string()] = json!({"description": "Success without a value"});
        }
        if one.void {
            return all;
        }
        let holds = match one.parted {
            Some(_) if place.carries == Carries::Nothing => None,
            Some(_) => Some(self.rest(one, Half::Output)),
            None => output,
        };
        let mut contents = Map::new();
        for form in place.forms() {
            match form {
                Form::Each(stream) => {
                    let each = match self.edition {
                        Edition::V31 => json!({}),
                        Edition::V32 => stream_content(stream, holds.clone()),
                    };
                    contents.insert(stream.media().to_owned(), each);
                }
                Form::One(kind) => {
                    if let Value::Object(one) = representation(kind, holds.clone()) {
                        contents.extend(one);
                    }
                }
            }
        }
        let mut success = json!({"description": success(one)});
        // Every member stands in the header then.
        if place.carries != Carries::Nothing {
            success["content"] = contents.into();
        }
        for told in &one.told {
            let schema = self.member(one, Half::Output, &told.member);
            let mut header = content(schema);
            header["description"] = format!("{} of the operation's value", told.member).into();
            header["required"] = told.required.into();
            success["headers"][told.field.as_str()] = header;
        }
        all[place.success.to_string()] = success;
        all
    }
}

/// What a caller has to know of a success before it asks for one of its representations.
fn success(one: &Exposed) -> String {
    let place = &one.place;
    let text = place
        .forms()
        .any(|it| it == Form::One(Representation::Text));
    let several = place.negotiates();
    let mut said = match place.stream {
        Some(_) => EACH.to_owned(),
        None if text && !several => format!("{VALUE}. {SIGNATURE}"),
        None => VALUE.to_owned(),
    };
    if !several {
        return said;
    }
    if text {
        said.push_str(&format!(
            ". As {}: {SIGNATURE}",
            Representation::Text.media()
        ));
    }
    if let Some(stream) = place.stream {
        if !text {
            said.push('.');
        }
        let single: Vec<_> = place.also.iter().map(|it| it.media()).collect();
        said.push_str(&format!(
            " An answer as {} holds exactly one value. If the call gives no value or more than one, it fails after it has run. Ask for {} to get every value",
            single.join(" or "),
            stream.media()
        ));
    }
    said
}

/// OpenAPI 3.2 §4.14.3.1 describes a record separately from the whole stream.
/// For events (§4.14.4), `$json(data)` recovers the operation's value from a string.
fn stream_content(stream: Stream, output: Option<Value>) -> Value {
    match stream {
        Stream::Lines => output.map_or(json!({}), |item| json!({"itemSchema": item})),
        Stream::Events => {
            let mut data = json!({"type": "string", "contentMediaType": "application/json"});
            if let Some(schema) = output {
                data["contentSchema"] = schema;
            }
            json!({"itemSchema": {
                "type": "object", "required": ["data"], "properties": {"data": data}
            }})
        }
    }
}
