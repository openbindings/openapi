//! The answers that a description declares, and whether an answer is one of them.
use dynamic_openapi_client::inspect::MediaType;
use http::{Response, StatusCode, header};
use serde_json::{Value, json};

/// The media type of a refusal's reason, where nobody states another form.
pub(crate) const REASON: &str = "text/plain; charset=utf-8";
/// The media type of problem details (RFC 9457).
pub(crate) const PROBLEM: &str = "application/problem+json";

/// One Response Object, under its key.
#[derive(Clone, Debug)]
pub(crate) struct Declared {
    /// A status, a range or `default`.
    pub key: String,
    /// Each media type with its Media Type Object, where the answer has content.
    pub content: Option<Vec<(String, Value)>>,
    pub headers: Vec<Field>,
    /// It stands in another document, which is not read here.
    pub far: bool,
}
/// A response header that is declared.
#[derive(Clone, Debug)]
pub(crate) struct Field {
    pub name: String,
    /// Whether every answer has it. It counts as so where its declaration cannot be read.
    pub required: bool,
    pub schema: Option<Value>,
}

/// How the reason of a refused request is written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reason {
    Text,
    /// The declaration has no content.
    Nothing,
    Problem,
}

/// Whether a response key speaks of a status, and how closely. `default` speaks of every other.
pub(crate) fn covers(key: &str, status: u16) -> Option<u8> {
    match key {
        _ if key == status.to_string() => Some(0),
        _ if key == format!("{}XX", status / 100) => Some(1),
        "default" => Some(2),
        _ => None,
    }
}
/// What is declared for a status: the exact code before a range, and a range before `default`.
pub(crate) fn closest(all: &[Declared], status: u16) -> Option<&Declared> {
    let speaking = all.iter().filter(|it| covers(&it.key, status).is_some());
    speaking.min_by_key(|it| covers(&it.key, status))
}

/// How closely a declared media type or range names what an answer has, if it does. OpenAPI
/// takes the most specific one, and OA31-033 states the order.
fn names(declared: &str, media: &MediaType) -> Option<(u8, usize)> {
    let declared = MediaType::parse(declared)?;
    let rank = match declared.subtype() {
        _ if declared.essence() == media.essence() => 3,
        "*" if declared.top_level() == "*" => 0,
        _ if declared.top_level() != media.top_level() => return None,
        "*" => 1,
        // A suffix, as in `application/*+json`.
        sub => {
            let end = sub.strip_prefix('*').filter(|it| it.starts_with('+'))?;
            media.subtype().ends_with(end).then_some(2)?
        }
    };
    let mut stated = declared.parameters();
    let same = stated.all(|(name, value)| media.parameter(name) == Some(value));
    same.then(|| (rank, declared.parameters().count()))
}

impl Declared {
    /// `last` follows the references of an object in it, and gives nothing if it cannot.
    pub fn read(key: &str, response: &Value, last: impl Fn(&Value) -> Option<Value>) -> Self {
        let content = response.get("content").and_then(Value::as_object);
        let headers = response.get("headers").and_then(Value::as_object);
        // OpenAPI ignores a declaration of this field.
        let headers = headers.into_iter().flatten();
        let headers = headers.filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
        Self {
            key: key.to_owned(),
            content: content.map(|all| {
                let read = |it: &Value| last(it).unwrap_or_else(|| it.clone());
                all.iter()
                    .map(|(name, it)| (name.clone(), read(it)))
                    .collect()
            }),
            headers: headers
                .map(|(name, header)| {
                    let read = last(header);
                    let required = read.as_ref().is_none_or(|it| it["required"] == true);
                    Field {
                        name: name.clone(),
                        required,
                        schema: read.and_then(|it| it.get("schema").cloned()),
                    }
                })
                .collect(),
            far: response.get("$ref").is_some(),
        }
    }
    /// The same for an answer to HEAD, which never has content, whatever is declared
    /// (RFC 9110 §9.3.2, OA31-119).
    pub fn bare(mut self) -> Self {
        self.content = None;
        self
    }
    /// The names of the fields that every answer has, or that one can have.
    pub fn fields(&self, required: bool) -> Vec<&str> {
        let all = self.headers.iter().filter(|it| it.required == required);
        all.map(|it| it.name.as_str()).collect()
    }
    fn media(&self) -> String {
        let all = self.content.iter().flatten().map(|(name, _)| &**name);
        all.collect::<Vec<_>>().join(", ")
    }
    /// The Media Type Object that speaks of a media type, if the answer can have that one.
    fn content(&self, media: &str) -> Option<&Value> {
        let sent = MediaType::parse(media)?;
        let all = self.content.iter().flatten();
        let all = all.filter_map(|(name, it)| Some((names(name, &sent)?, it)));
        all.max_by_key(|(how, _)| *how).map(|(_, it)| it)
    }

    /// Why an answer is none that this speaks of. Its content is not held against the schema.
    pub fn refuses(&self, answer: &Response<Vec<u8>>) -> Option<String> {
        let status = answer.status();
        let leads = status.is_redirection() && status != StatusCode::NOT_MODIFIED;
        if leads && answer.headers().contains_key(header::LOCATION) {
            return Some("callers can follow its Location, so it is no failure to them".into());
        }
        // Which of them counts, nobody can say (RFC 9110 §5.3).
        let types = answer.headers().get_all(header::CONTENT_TYPE);
        if types.iter().count() > 1 {
            return Some("it has the header field Content-Type twice".into());
        }
        if self.far {
            return None;
        }
        let sent = answer.headers().get(header::CONTENT_TYPE);
        let sent = sent.and_then(|it| it.to_str().ok());
        match &self.content {
            // It never has content, whatever is declared.
            _ if answer.status() == StatusCode::NOT_MODIFIED => {}
            None if answer.body().is_empty() => {}
            None => return Some("its declaration has no content".into()),
            Some(_) if sent.is_some_and(|it| self.content(it).is_some()) => {}
            Some(_) => {
                return Some(format!(
                    "its declaration has content of the type {}, and this answer has none of that type",
                    self.media()
                ));
            }
        }
        let missing = |name: &&str| !answer.headers().contains_key(*name);
        let missing = self.fields(true).into_iter().find(missing);
        missing.map(|name| format!("its declaration requires the header field {name}"))
    }

    /// How the reason of a refusal is written so that it is certainly what is declared.
    /// `holds` says whether every value of the second schema is one of the first.
    pub fn reason(
        &self,
        status: u16,
        mut holds: impl FnMut(&Value, Value) -> bool,
    ) -> Result<Reason, String> {
        if self.far {
            return Err("its declaration stands in another document".into());
        }
        if let Some(name) = self.fields(true).first() {
            return Err(format!("its declaration requires the header field {name}"));
        }
        if self.content.is_none() {
            return Ok(Reason::Nothing);
        }
        let text = json!({"type": "string"});
        let problem = json!({
            "type": "object", "required": ["title", "status", "detail"],
            "properties": {"title": text, "status": {"const": status}, "detail": text},
            "additionalProperties": false
        });
        let mut narrow = "";
        for (media, form, written) in [
            (REASON, Reason::Text, text),
            (PROBLEM, Reason::Problem, problem),
        ] {
            let Some(stated) = self.content(media) else {
                continue;
            };
            match (stated.get("$ref"), stated.get("schema")) {
                (None, None) => return Ok(form),
                (None, Some(schema)) if *schema == written || holds(schema, written.clone()) => {
                    return Ok(form);
                }
                _ => narrow = ", with a schema that may not allow the reason",
            }
        }
        Err(format!("its declaration has {}{narrow}", self.media()))
    }
}
