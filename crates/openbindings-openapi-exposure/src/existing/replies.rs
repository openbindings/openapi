//! The answers that a source declares for one operation.
use super::{
    compare::{Schemas, holds},
    routes::chain,
    security::Unauthorized,
};
use crate::{
    Representation, Undeclared,
    declared::{Declared, Reason, covers},
    exposed::can_fail,
    place::Carries,
    text::unread,
};
use dynamic_openapi_client::inspect::MediaType;
use http::{HeaderValue, Response, StatusCode, header};
use openbindings::JsonValue;
use serde_json::Value;
use std::collections::BTreeMap;

/// A representation, and the schema that the source states for it.
pub(super) type Written = (Representation, Option<Value>);

/// One declared answer.
pub(super) struct Reply {
    pub declared: Declared,
    /// How this package writes each of its media types, or why it does not.
    written: Vec<(String, Result<Written, String>)>,
}

/// What the binding's `output` says, as a member map.
pub(super) struct Mapped {
    pub carries: Carries,
    pub headers: Vec<(String, String)>,
}

/// What the host's results become.
pub(super) struct Answers {
    replies: Vec<Reply>,
    /// Response keys that the binding's `failure` lists, whose answers callers read as values.
    values: Vec<String>,
    pub value: Option<u16>,
    pub empty: Option<u16>,
    /// The method is HEAD, so no answer has content.
    pub head: bool,
    /// What a 401 among `values` is.
    pub unauthorized: Unauthorized,
    /// The representations of a value, the preferred one first, each with its schema.
    pub forms: Vec<Written>,
    notes: Vec<String>,
}

const PROXY: &str = "callers take it for a proxy's";
const EITHER: &str = "some callers read it as a value and others as a request to sign in";
const EMPTY: &str = "an answer with this status has no content";

/// The representation of a request body, which has one declared media type.
pub(super) fn representation(holder: &Value, choice: Option<&Value>) -> Result<Written, String> {
    let content = holder.get("content").and_then(Value::as_object);
    let content = content.ok_or("it declares no content")?;
    let mut entries = content.iter();
    let (Some((name, entry)), None) = (entries.next(), entries.next()) else {
        let names: Vec<_> = content.keys().map(String::as_str).collect();
        return Err(format!(
            "it declares {} media types ({}), and this reader serves exactly one",
            names.len(),
            names.join(", ")
        ));
    };
    let declared = MediaType::parse(name).ok_or_else(|| format!("{name} is no media type"))?;
    if let Some(choice) = choice
        && choice.as_str().and_then(MediaType::parse).as_ref() != Some(&declared)
    {
        return Err(format!(
            "the binding's media is not {name}, which the source declares"
        ));
    }
    written(name, entry)
}

/// How this package reads or writes a declared media type.
fn written(name: &str, entry: &Value) -> Result<Written, String> {
    let declared = MediaType::parse(name).ok_or_else(|| format!("{name} is no media type"))?;
    let schema = entry.get("schema").cloned();
    if name == "application/json" {
        return Ok((Representation::Json, schema));
    }
    let fields = entry
        .as_object()
        .ok_or("its media type object is missing")?;
    let plain = ["schema", "example", "examples"];
    if let Some(field) = fields
        .keys()
        .find(|name| !plain.contains(&&***name) && !name.starts_with("x-"))
    {
        return Err(format!(
            "{name} states {field}, which this reader does not take"
        ));
    }
    if Representation::Text.accepts(&declared) {
        let any = || serde_json::json!({"type":"string"});
        return Ok((Representation::Text, Some(schema.unwrap_or_else(any))));
    }
    // Exposures::new checks the operation's Base64 schema. The raw wire
    // representation does not carry an encoded JSON string.
    if Representation::Binary.accepts(&declared) && schema.is_none() {
        return Ok((Representation::Binary, None));
    }
    Err(format!("{name} needs a reader that is not here"))
}

// Each supported response has one concrete key matching what answer() emits.
// OA31-105 permits extra parameters there. OA31-117 requires the actual answer
// to carry every selected parameter apart from a JSON charset.
fn admits(choice: &Value, media: Representation) -> bool {
    let Some(selected) = choice
        .as_str()
        .filter(|s| !s.contains('*'))
        .and_then(|s| MediaType::parse(s.trim_matches([' ', '\t'])))
    else {
        return false;
    };
    let emitted = MediaType::parse(media.media()).expect("fixed response media type");
    selected.essence() == emitted.essence()
        && !selected.repeats_a_parameter()
        && selected.parameters().all(|(name, value)| {
            emitted.is_json() && name == "charset" || emitted.parameter(name) == Some(value)
        })
}

impl Reply {
    pub fn read(root: &Value, key: &str, response: &Value) -> Self {
        let declared = Declared::read(key, response, |it| {
            let (found, unread) = chain(root, it);
            found
                .last()
                .filter(|_| unread.is_none())
                .map(|it| (*it).clone())
        });
        let media = declared.content.iter().flatten();
        let media = media.map(|(name, it)| (name.clone(), written(name, it)));
        Self {
            written: media.collect(),
            declared,
        }
    }
    /// The same where the answer never has content.
    pub fn bare(self) -> Self {
        Self {
            declared: self.declared.bare(),
            written: vec![],
        }
    }
    /// The schema that is stated for JSON, where this answer can be written as such.
    fn json(&self) -> Option<Option<&Value>> {
        let mut all = self.written.iter().filter_map(|(_, it)| it.as_ref().ok());
        let (_, schema) = all.find(|(it, _)| *it == Representation::Json)?;
        Some(schema.as_ref())
    }
}

impl Answers {
    /// Chooses the statuses of success, and how a value is written. `chosen` are the statuses
    /// that the author states. `fits` says whether a representation can hold what the content
    /// has of the output.
    pub fn new(
        replies: Vec<Reply>,
        values: Vec<String>,
        chosen: &[u16],
        selected: Option<&Value>,
        mapped: Option<&Mapped>,
        fits: impl Fn(Representation) -> Result<(), &'static str>,
    ) -> Result<Self, String> {
        let mut one = Self {
            replies,
            values,
            value: None,
            empty: None,
            head: false,
            unauthorized: Unauthorized::Either,
            forms: vec![],
            notes: vec![],
        };
        for status in chosen {
            if !(200..300).contains(status) {
                return Err(format!("{status} is no success status"));
            }
            let reply = one.declared(*status).ok_or_else(|| {
                format!("the source declares no {status}, which Mount::success states")
            })?;
            let slot = match reply.declared.content.is_some() {
                true => &mut one.value,
                false => &mut one.empty,
            };
            if slot.replace(*status).is_some() {
                return Err("Mount::success states two statuses for one kind of success".into());
            }
        }
        one.value = one.only(true, one.value)?;
        one.empty = one.only(false, one.empty)?;
        if one.value.is_none() && one.empty.is_none() {
            return Err("the source declares no success. If `default` stands for it, choose its status with Mount::success".into());
        }
        if let Some(mapped) = mapped {
            one.mapped(&mapped.carries)?;
        }
        let reply = one.value.and_then(|status| one.declared(status));
        if reply.is_some_and(|it| it.declared.content.is_some()) {
            let (forms, notes) = one.written(selected, fits)?;
            one.forms = forms;
            one.notes.extend(notes);
        } else if selected.is_some() {
            return Err("the binding selects media for an undeclared response body".into());
        }
        let mapped = mapped.map(|it| &*it.headers).unwrap_or_default();
        let negotiated = one.negotiated();
        for status in one.value.into_iter().chain(one.empty) {
            let reply = one.declared(status).expect("chosen from them");
            let mut missing = reply.declared.fields(true);
            missing.retain(|name| !negotiated(name) && !has(mapped, name));
            if !missing.is_empty() {
                return Err(format!(
                    "the source requires the response header {} with {status}, and no part of the output is mapped to it",
                    missing.join(", ")
                ));
            }
        }
        Ok(one)
    }
    /// With a member map callers always read an object, so every success has a value (OA31-045).
    fn mapped(&mut self, carries: &Carries) -> Result<(), String> {
        let other = match (carries, self.value, self.empty) {
            (Carries::Nothing, _, None) => {
                return Err("the source declares content with its success, and the binding's output does not say which member it is".into());
            }
            (Carries::Nothing, _, Some(_)) => std::mem::replace(&mut self.value, self.empty.take()),
            (_, None, _) => {
                return Err("the binding's output has a member for the content, and the source declares no success with content".into());
            }
            (_, Some(_), _) => self.empty.take(),
        };
        if let Some(status) = other {
            self.notes.push(format!(
                "the source also declares the success {status}, which is never given here: the binding's output says what the other one holds"
            ));
        }
        Ok(())
    }
    /// The representations of the success with a value, and what is to be known of the others.
    fn written(
        &self,
        selected: Option<&Value>,
        fits: impl Fn(Representation) -> Result<(), &'static str>,
    ) -> Result<(Vec<Written>, Vec<String>), String> {
        let status = self.value.expect("has content");
        let reply = self.declared(status).expect("chosen from them");
        let mut forms = Vec::<Written>::new();
        let mut others = Vec::new();
        for (name, it) in &reply.written {
            match it {
                // The one that is there is judged with the operation, as in a new description.
                Ok(form) if reply.written.len() > 1 => match fits(form.0) {
                    Ok(()) => forms.push(form.clone()),
                    Err(why) => others.push(format!("{name}: {why}")),
                },
                Ok(form) => forms.push(form.clone()),
                Err(why) => others.push(why.clone()),
            }
        }
        if forms.is_empty() {
            let why = match others.is_empty() {
                true => "it declares 0 media types".to_owned(),
                false => others.join("; "),
            };
            return Err(format!("the answer {status}: {why}"));
        }
        // The order in which a source lists them says nothing. The selected one is preferred.
        let rank = |it: Representation| match it {
            Representation::Json => 0,
            Representation::Text => 1,
            Representation::Binary => 2,
        };
        forms.sort_by_key(|(it, _)| rank(*it));
        forms.dedup_by_key(|(it, _)| *it);
        if let Some(choice) = selected {
            let Some(first) = forms.iter().position(|(it, _)| admits(choice, *it)) else {
                return Err("the answer cannot satisfy the selected response media type".into());
            };
            forms[..=first].rotate_right(1);
        }
        let notes = others.into_iter().map(|why| {
            format!("the source declares another representation with {status}, which is never given here: {why}")
        });
        Ok((forms, notes.collect()))
    }
    /// Whether every success has this header by itself: `Vary`, where `Accept` decides.
    fn negotiated(&self) -> impl Fn(&str) -> bool + use<> {
        let several = self.forms.len() > 1;
        move |name| several && name.eq_ignore_ascii_case("vary")
    }
    /// The status of a success with a value, or without one, where the source leaves no choice.
    fn only(&self, with_value: bool, stated: Option<u16>) -> Result<Option<u16>, String> {
        if stated.is_some() {
            return Ok(stated);
        }
        let keys: Vec<_> = (self.replies.iter())
            .map(|it| &it.declared)
            .filter(|it| it.key.starts_with('2') && it.content.is_some() == with_value)
            .map(|it| &*it.key)
            .collect();
        let exact: Vec<_> = keys.iter().filter_map(|it| it.parse().ok()).collect();
        let kind = if with_value { "with" } else { "without" };
        match &*exact {
            [one] => Ok(Some(*one)),
            [] if keys.is_empty() => Ok(None),
            [] => Err(format!(
                "a success {kind} a value is declared as 2XX. Choose its status with Mount::success"
            )),
            _ => Err(format!(
                "the source declares several successes {kind} a value ({}). Choose one with Mount::success",
                keys.join(", ")
            )),
        }
    }
    fn declared(&self, status: u16) -> Option<&Reply> {
        let speaking = self.replies.iter();
        let speaking = speaking.filter(|it| covers(&it.declared.key, status).is_some());
        speaking.min_by_key(|it| covers(&it.declared.key, status))
    }
    /// Whether the binding's `failure` lists this status. Callers read such an answer as a
    /// value, apart from a 401 (see [`Unauthorized`]) and a 407 (OA31-117).
    pub fn is_value(&self, status: u16) -> bool {
        can_fail(status) && self.values.iter().any(|key| covers(key, status).is_some())
    }
    /// The schema that the source states for each success with content, and which answer it is.
    /// Raw bytes have none.
    pub fn successes(&self) -> Vec<(String, Value)> {
        let (Some(status), several) = (self.value, self.forms.len() > 1) else {
            return vec![];
        };
        let said = self.forms.iter();
        let said = said.filter(|(it, _)| *it != Representation::Binary);
        said.map(|(it, schema)| {
            let what = match several {
                true => format!("the answer {status} as {}", it.media()),
                false => format!("the answer {status}"),
            };
            (what, schema.clone().unwrap_or_else(any))
        })
        .collect()
    }
    /// The same for each value that comes with a failure status. Where a 401 asks for a login,
    /// some callers still read a value from one that `failure` names itself.
    pub fn outcomes(&self) -> Vec<(String, Value)> {
        let named = self.values.iter().any(|key| key == "401");
        let all = self.reached().into_iter().filter_map(|(key, reply)| {
            let schema = reply.json().filter(|_| named || self.answers(key))?;
            Some((
                format!("the answer {key}"),
                schema.cloned().unwrap_or_else(any),
            ))
        });
        all.collect()
    }
    /// Whether the host answers with a value there, and with no request to sign in.
    fn answers(&self, key: &str) -> bool {
        key != "401" || self.unauthorized == Unauthorized::Value
    }
    /// The declarations of the answers that callers read as values, each by its status or
    /// range. A listed range reaches every status in it, also one that is declared by itself, and
    /// `default` speaks for a range without a declaration.
    fn reached(&self) -> BTreeMap<&str, &Reply> {
        let listed = self.values.iter().filter_map(|key| {
            let reply = match key.parse::<u16>() {
                Ok(status) => self.declared(status),
                Err(_) => self.reply(key).or_else(|| self.reply("default")),
            };
            Some((&**key, reply?))
        });
        let exact = self.replies.iter().map(|it| (&*it.declared.key, it));
        let exact = exact.filter(|(key, _)| key.parse::<u16>().is_ok_and(|it| self.is_value(it)));
        let mut all: BTreeMap<_, _> = listed.chain(exact).collect();
        // Callers take it for a proxy's, whatever is listed.
        all.remove("407");
        all
    }
    fn reply(&self, key: &str) -> Option<&Reply> {
        self.replies.iter().find(|it| it.declared.key == key)
    }
    /// The declared header of the success with a value.
    pub fn header(&self, name: &str) -> Option<&crate::declared::Field> {
        let headers = &self.declared(self.value?)?.declared.headers;
        headers.iter().find(|it| it.name.eq_ignore_ascii_case(name))
    }
    /// How each refusal of this package is written, or why it cannot be, and what the author
    /// should know of it. `can` are the statuses that a request here can be refused with.
    pub fn reasons(
        &self,
        can: &[u16],
        source: &Schemas,
    ) -> (BTreeMap<u16, Result<Reason, String>>, Vec<String>) {
        let (mut reasons, mut notes) = (BTreeMap::new(), vec![]);
        for status in [400, 405, 406, 415] {
            let said = self.declared(status).map(|it| {
                let holds = |schema: &Value, written| holds(source, schema, written);
                it.declared.reason(status, holds)
            });
            let what = match &said {
                None if self.head => "which the source does not declare. The caller does not receive the reason, as an answer to HEAD has no content".to_owned(),
                Some(Ok(_)) if self.head => "and the caller does not receive the reason, as an answer to HEAD has no content".to_owned(),
                None => "which the source does not declare. The caller receives the reason as plain text".to_owned(),
                Some(Ok(Reason::Nothing)) => "and the caller does not receive the reason, as the source declares no content".to_owned(),
                Some(Err(why)) => {
                    if can.contains(&status) && !self.is_value(status) {
                        notes.push(format!(
                            "a request that is refused here cannot be answered with {status} and the reason: {why}. Mounted::refuse is an error then, and Mounted::failure can answer with what the source declares"
                        ));
                    }
                    reasons.insert(status, Err(why.clone()));
                    continue;
                }
                Some(Ok(_)) => String::new(),
            };
            if !what.is_empty() && can.contains(&status) && !self.is_value(status) {
                notes.push(format!(
                    "a request that is refused here is answered with {status}, {what}"
                ));
            }
            reasons.insert(status, said.unwrap_or(Ok(Reason::Text)));
        }
        (reasons, notes)
    }
    /// What the author should know of the declared answers. `refusals` are the statuses that
    /// this package refuses requests with. `gives` says whether the operation can have a
    /// value, and whether it can have none. `mapped` are the response headers that hold a
    /// member of the output.
    pub fn notes(
        &self,
        refusals: &[u16],
        gives: (bool, bool),
        mapped: &[(String, String)],
    ) -> Vec<String> {
        let (mut notes, negotiated) = (self.notes.clone(), self.negotiated());
        for (status, can, kind) in [
            (self.value, gives.0, "with"),
            (self.empty, gives.1, "without"),
        ] {
            let Some(status) = status else {
                if can {
                    notes.push(format!(
                        "the source declares no success {kind} a value, so such a result cannot be answered"
                    ));
                }
                continue;
            };
            let reply = self.declared(status).expect("chosen from them");
            let mut headers = reply.declared.fields(false);
            headers.retain(|name| !negotiated(name) && !has(mapped, name));
            if !headers.is_empty() {
                notes.push(format!(
                    "the source describes the response header {} with {status}, and the answer here has none",
                    headers.join(", ")
                ));
            }
        }
        if self.is_value(401) && self.declared(401).is_some() {
            match self.unauthorized {
                Unauthorized::Value => (),
                Unauthorized::SignIn => notes.push(
                    "callers read a 401 as a request to sign in, which Mounted::failure gives. After a redirect, or where a request that is not safe can have been sent twice, they read its content as a value, so give it one that the output allows"
                        .to_owned(),
                ),
                Unauthorized::Either => notes.push(
                    "some callers read a 401 as a value and others as a request to sign in, so none is given here"
                        .to_owned(),
                ),
            }
        }
        let reached = self.reached().into_iter();
        for (key, reply) in reached.filter(|(key, _)| self.answers(key)) {
            let why = match (&*reply.written, reply.declared.fields(true).first()) {
                (_, Some(name)) => needs(name),
                _ if reply.declared.content.is_none() || reply.json().is_some() => continue,
                ([(_, Err(why))], _) => why.clone(),
                _ => "only JSON can be written there".to_owned(),
            };
            notes.push(format!(
                "callers read {key} as a value, and it cannot be answered here: {why}"
            ));
        }
        for status in refusals.iter().filter(|it| self.is_value(**it)) {
            notes.push(format!(
                "a request that is refused here cannot be answered with {status} and the reason, which callers read as a value of the operation. Mounted::refuse is an error then"
            ));
        }
        notes
    }
    /// A value that comes with a status which the binding's `failure` lists.
    pub fn outcome(
        &self,
        status: StatusCode,
        value: Option<&JsonValue>,
    ) -> Result<Response<Vec<u8>>, Undeclared> {
        let no = |why: &str| Err(Undeclared(format!("{status}: {why}")));
        if !self.is_value(status.as_u16()) {
            return no("callers do not read it as a value");
        }
        match (status.as_u16(), self.unauthorized) {
            (407, _) => return no(PROXY),
            (401, Unauthorized::SignIn) => {
                return no("callers read it as a request to sign in, which Mounted::failure gives");
            }
            (401, Unauthorized::Either) => return no(EITHER),
            (304, _) if value.is_some() => return no(EMPTY),
            _ => (),
        }
        let Some(reply) = self.declared(status.as_u16()) else {
            return no("the source does not declare it");
        };
        if let Some(name) = reply.declared.fields(true).first() {
            return no(&needs(name));
        }
        if let Some(why) = value.and_then(|it| unread(it.view())) {
            return no(&format!("the value cannot be answered: {why}"));
        }
        let mut answer = Response::new(vec![]);
        *answer.status_mut() = status;
        match (value, &reply.declared.content) {
            (None, None) => {}
            (Some(value), Some(_)) if reply.json().is_some() => {
                let media = HeaderValue::from_static(Representation::Json.media());
                answer.headers_mut().insert(header::CONTENT_TYPE, media);
                *answer.body_mut() = value.bytes().into_owned();
            }
            (Some(_), Some(_)) => return no("its content cannot be written here"),
            (Some(_), None) => return no("the source declares no content for it"),
            (None, Some(_)) => return no("the source declares content for it"),
        }
        Ok(answer)
    }
    /// A failure in the host's own words, if it is one that the source declares.
    pub fn failure(&self, answer: Response<Vec<u8>>) -> Result<Response<Vec<u8>>, Undeclared> {
        let status = answer.status();
        let no = |why: &str| Err(Undeclared(format!("{status}: {why}")));
        if !can_fail(status.as_u16()) {
            return no("it is no failure");
        }
        if status == StatusCode::NOT_MODIFIED && !answer.body().is_empty() {
            return no(EMPTY);
        }
        if self.is_value(status.as_u16()) {
            match (status.as_u16(), self.unauthorized) {
                (401, Unauthorized::SignIn) => (),
                (401, Unauthorized::Either) => return no(EITHER),
                (407, _) => return no(PROXY),
                _ => return no("callers read it as a value, which Mounted::outcome gives"),
            }
        }
        let Some(reply) = self.declared(status.as_u16()) else {
            return no("the source does not declare it");
        };
        match reply.declared.refuses(&answer) {
            Some(why) => no(&why),
            None => Ok(answer),
        }
    }
}

/// Whether the binding's output puts a member into this header.
fn has(mapped: &[(String, String)], name: &str) -> bool {
    mapped.iter().any(|(it, _)| it.eq_ignore_ascii_case(name))
}
/// A value with a failure status is the whole content (OA31-046), so no member fills a header.
fn needs(name: &str) -> String {
    format!("the source requires the header field {name} with it, which no value here fills")
}

/// Without a schema any value is described.
fn any() -> Value {
    serde_json::json!({})
}
