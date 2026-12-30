//! What one existing binding puts into a request.
use super::{
    Mount,
    back::{Back, Made, Must, Native, blank},
    compare::{Question, Schemas, apart, types, without},
    replies::{Answers, Mapped, Reply, representation},
    security,
    unfilled::{Spot, Unfilled, unfilled},
};
use crate::{
    At, Edition, Limit, Loss, Place, Representation,
    declared::Reason,
    exposed::{output, unsendable},
    parameters::{Codec, Key, Written},
    place::{Body, Carries, Entry},
    schemas::token,
    shape::{Member, Shape},
    text::{Keys, Scalar, Texts, fields, query_text},
};
use dynamic_openapi_client::{ParameterLocation, exact, inspect::NegotiationDescription};
use openbindings::{ConformantDocument, JsonKind, JsonRef, JsonValue};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Plan {
    pub place: Place,
    pub back: Back,
    pub absent: Vec<Unfilled>,
    /// Declared parameters that only a login supplies, and that every request has.
    pub needed: Vec<(Spot, String)>,
    pub body_required: bool,
    pub answers: Answers,
    pub reasons: BTreeMap<u16, Result<Reason, String>>,
    pub keys: Vec<Key>,
    /// The API keys in a cookie.
    pub cookies: Vec<Key>,
    /// The API keys in a header field.
    pub headers: Vec<Key>,
    pub security: Value,
    pub notes: Vec<String>,
    pub questions: Vec<Question>,
}

/// One binding, and what its source says of its target.
pub(super) struct Asked<'a> {
    pub document: &'a ConformantDocument,
    pub mount: &'a Mount,
    pub operation: &'a str,
    pub data: JsonRef<'a>,
    pub method: &'a str,
    pub path: &'a str,
    pub edition: Edition,
    pub described: &'a NegotiationDescription,
    /// The Operation Object.
    pub target: &'a Value,
}

/// What a place in the request holds.
enum Holds {
    Member(String),
    Constant(JsonValue),
}
struct Wanted {
    at: &'static str,
    name: String,
    holds: Holds,
}
enum Content {
    /// The input value itself.
    Whole,
    Rest,
    One(Holds),
}
struct Declared {
    at: &'static str,
    name: String,
    required: bool,
    is_key: bool,
    /// The Parameter Object, with its references followed.
    object: Value,
}

impl Declared {
    /// The caller's HTTP stack or a browser sends such fields itself, whatever the input says.
    fn comes_anyway(&self) -> bool {
        let agent = self.name.eq_ignore_ascii_case("user-agent");
        self.at == "header" && (agent || unsendable(&self.name).is_some())
    }
}

fn location(at: ParameterLocation) -> &'static str {
    match at {
        ParameterLocation::Path => "path",
        ParameterLocation::Query => "query",
        ParameterLocation::QueryString => "querystring",
        ParameterLocation::Header => "header",
        ParameterLocation::Cookie => "cookie",
    }
}
fn same(at: &str, one: &str, other: &str) -> bool {
    one == other || (at == "header" && one.eq_ignore_ascii_case(other))
}
pub(super) fn value(node: &exact::Value) -> Value {
    serde_json::from_str(node.raw()).unwrap_or(Value::Null)
}

/// What an input expression says that can be turned round: the input is the native request, or
/// it is the body.
fn identity(expression: &str) -> Option<bool> {
    let expression = expression.trim();
    if expression == "$" {
        return Some(true);
    }
    let inner = expression.strip_prefix('{')?.strip_suffix('}')?.trim();
    let after = inner
        .strip_prefix("\"body\"")
        .or_else(|| inner.strip_prefix("'body'"))?;
    let value = after.trim_start().strip_prefix(':')?;
    (value.trim() == "$").then_some(false)
}

/// The declared answers, and how each refusal of this package is written.
type Results = (Answers, BTreeMap<u16, Result<Reason, String>>);

/// What the binding's `output` says, if it is a member map (OA31-045).
fn mapped(stated: JsonRef<'_>) -> Result<Mapped, String> {
    let members = stated.members().ok_or(
        "the binding's output is an expression, which cannot be turned round. A member map can",
    )?;
    let mut found = Mapped {
        carries: Carries::Nothing,
        headers: vec![],
    };
    let text = |it: JsonRef<'_>| it.as_str().map(|it| it.into_owned());
    for part in members {
        match part.name.as_str().as_deref() {
            Some("body") => {
                found.carries = match text(part.value) {
                    Some(name) if name == "*" => Carries::Rest,
                    Some(name) => Carries::Member(name),
                    None => return Err("the binding's output has a body that is no name".into()),
                }
            }
            Some("header") => {
                let fields = part.value.members();
                for field in fields.ok_or("the binding's output has a header that is no map")? {
                    let pair = field.name.as_str().zip(text(field.value));
                    let (name, member) =
                        pair.ok_or("the binding's output has a header that is no name")?;
                    found.headers.push((name.into_owned(), member));
                }
            }
            _ => return Err("the binding's output has a part that is not read here".into()),
        }
    }
    Ok(found)
}

/// The binding, on its way to a [`Plan`].
struct Draft<'a> {
    asked: &'a Asked<'a>,
    source: &'a mut Schemas,
    own: &'a mut Schemas,
    shape: Shape,
    place: Place,
    back: Back,
    /// Where the schema of each member of the input stands.
    stands: BTreeMap<String, String>,
    /// Members that have a place, each with its first one.
    placed: Vec<(String, String)>,
    absent: Vec<Unfilled>,
    needed: Vec<(Spot, String)>,
    notes: Vec<String>,
    questions: Vec<Question>,
    wrong: Vec<(Limit, String)>,
}

/// Reads one binding, or gives every reason why it is not mounted.
pub(super) fn plan(
    asked: &Asked<'_>,
    source: &mut Schemas,
    own: &mut Schemas,
) -> Result<Plan, Vec<(Limit, String)>> {
    let mut draft = Draft {
        asked,
        source,
        own,
        shape: Shape::read(asked.document, asked.operation),
        place: Place::at(asked.method, asked.path),
        back: Back::default(),
        stands: BTreeMap::new(),
        placed: vec![],
        absent: vec![],
        needed: vec![],
        notes: vec![],
        questions: vec![],
        wrong: vec![],
    };
    draft.place.existing = true;
    draft.place.accept = asked.mount.accept.clone();
    let done = draft.all();
    let Draft {
        place,
        back,
        absent,
        needed,
        notes,
        questions,
        mut wrong,
        ..
    } = draft;
    match done {
        Ok((body_required, (answers, reasons), logins, security)) if wrong.is_empty() => Ok(Plan {
            place,
            back,
            absent,
            needed,
            body_required,
            answers,
            reasons,
            keys: logins.query,
            cookies: logins.cookies,
            headers: logins.headers,
            security,
            notes,
            questions,
        }),
        Ok(_) => Err(wrong),
        Err(why) => {
            wrong.push((Limit::Package, why));
            Err(wrong)
        }
    }
}

impl Draft<'_> {
    fn all(&mut self) -> Result<(bool, Results, security::Keys, Value), String> {
        let asked = self.asked;
        let root = self.source.root.clone();
        let members = asked.data.members().ok_or("missing binding data")?;
        for name in members.filter_map(|it| Some(it.name.as_str()?.into_owned())) {
            let known = [
                "path",
                "method",
                "additionalMethod",
                "media",
                "responseMedia",
                "arrayFormat",
                "input",
                "output",
                "failure",
            ];
            if !known.contains(&&*name) && !name.starts_with("x-") {
                return Err(format!("the binding states {name}, which is not read here"));
            }
        }
        let plain = |name: &str| {
            let stated = asked.data.get(name)?;
            serde_json::from_str::<Value>(&stated.text()).ok()
        };

        // The answers. One to HEAD has no content, whatever the source declares (OA31-119).
        let head = asked.method == "HEAD";
        let failure = match plain("failure") {
            None => vec![],
            Some(Value::Array(keys)) => {
                let keys = keys.iter().map(|it| it.as_str().map(str::to_owned));
                keys.collect::<Option<Vec<_>>>()
                    .ok_or("failure has a response key that is no text")?
            }
            Some(_) => {
                return Err("the binding's failure is an expression, which cannot be turned round. An array of response keys can".into());
            }
        };
        let replies = asked.described.responses.iter();
        let replies = replies.map(|(key, it)| {
            let reply = Reply::read(&root, key, &value(&it.target));
            match head {
                true => reply.bare(),
                false => reply,
            }
        });
        let mut mapped = asked.data.get("output").map(mapped).transpose()?;
        if let Some(mapped) = mapped.as_mut().filter(|_| head) {
            mapped.carries = match &mapped.carries {
                Carries::Member(member) => {
                    return Err(format!(
                        "the binding's output takes {member} from the content, and an answer to HEAD has none (RFC 9110 §9.3.2, OA31-119)"
                    ));
                }
                _ => Carries::Nothing,
            };
        }
        let carries = mapped
            .as_ref()
            .map_or(Carries::Whole, |it| it.carries.clone());
        let holds = output(asked.document, asked.operation, &carries);
        let mut answers = Answers::new(
            replies.collect(),
            failure,
            &asked.mount.success,
            plain("responseMedia").as_ref().filter(|_| !head),
            mapped.as_ref(),
            |it| it.check(holds),
        )?;
        let mut forms = answers.forms.iter().map(|(it, _)| *it);
        self.place.response = forms.next().unwrap_or(Representation::Json);
        self.place.also = forms.collect();
        if let Some(status) = answers.value {
            self.place.success = status;
        }
        if let Some(status) = answers.empty {
            self.place.empty = status;
            if answers.value.is_none() && status == self.place.success {
                self.place.success = 201;
            }
        } else if self.place.success == self.place.empty {
            self.place.empty = 205;
        }
        self.place.carries = carries;
        let headers = mapped.map(|it| it.headers).unwrap_or_default();
        self.results(&answers, &headers);
        self.place.response_headers.clone_from(&headers);

        // The request.
        let mut declared: Vec<_> = (asked.described.parameters.iter())
            .map(|it| Declared {
                at: location(it.location()),
                name: it.name().to_owned(),
                required: it.required() || it.location() == ParameterLocation::Path,
                is_key: !it.api_keys.is_empty(),
                object: value(&it.resolved().target),
            })
            .collect();
        let queries = declared.iter().filter(|it| it.at == "query");
        let mut unfilled: BTreeSet<_> = queries.map(|it| it.name.clone()).collect();
        let (mut wanted, content) = self.wanted(&declared)?;
        // A member at several places is read at the first of them, and the path is the address.
        let order = ["path", "query", "querystring", "header", "cookie"];
        wanted.sort_by_key(|one| order.iter().position(|at| *at == one.at));
        let request = asked.described.request_body.as_ref();
        let request = request.map(|it| (value(&it.declaration.target), it.required));
        // A literal pair in the Paths key supplies its parameter and no input does (OA31-091).
        let literal = literal(&self.place.tail);
        let (supplied, stated): (Vec<_>, _) =
            (declared.into_iter()).partition(|it| it.at == "query" && literal.contains(&it.name));
        declared = stated;
        // A key that has the name of any other such pair cannot be sent.
        let fixed =
            |name: &str| literal.contains(name) && !supplied.iter().any(|it| it.name == name);
        let mut whole = None;
        let mut mapped = BTreeSet::new();
        for one in wanted {
            let found = declared
                .iter()
                .position(|it| it.at == one.at && same(one.at, &it.name, &one.name));
            let Some(found) = found else {
                let fixed = one.at == "query" && supplied.iter().any(|it| it.name == one.name);
                let why = match fixed {
                    true => format!(
                        "the binding fills {} in the query, and the path fixes its value",
                        one.name
                    ),
                    false => format!(
                        "the source declares no parameter {} in the {}",
                        one.name, one.at
                    ),
                };
                self.wrong.push((Limit::Mapping, why));
                continue;
            };
            let parameter = declared.remove(found);
            if one.at == "querystring" && parameter.required {
                whole = Some(parameter.name.clone());
            }
            let sent = self.slot(&parameter, one.holds).unwrap_or_else(|why| {
                let why = format!("{} in the {}: {why}", parameter.name, parameter.at);
                self.wrong.push((Limit::Package, why));
                true
            });
            if sent && one.at != "path" {
                let name = match one.at {
                    "header" => parameter.name.to_ascii_lowercase(),
                    _ => parameter.name.clone(),
                };
                mapped.insert((one.at, name));
            }
        }
        unfilled.retain(|name| !mapped.contains(&("query", name.clone())));
        self.formats(&unfilled, plain("arrayFormat"));
        let cookies = mapped.contains(&("header", "cookie".to_owned()));
        for entry in self.place.cookie.iter().filter(|_| cookies) {
            let why =
                security::adds_a_pair(&format!("the binding fills the cookie {}", entry.wire));
            self.wrong.push((Limit::Mapping, why));
        }
        for parameter in declared {
            self.unmapped(parameter, cookies);
        }
        if cookies {
            self.release("the mapped Cookie header");
        }
        let mut body_required = false;
        self.place.body = Some(Body::Nothing);
        match (request, content) {
            (Some((object, required)), Some(content)) => {
                let (written, schema) = representation(&object, plain("media").as_ref())
                    .map_err(|why| format!("the request body: {why}"))?;
                self.place.request = written;
                body_required = required;
                self.body(content, required, written, schema);
            }
            (None, Some(_)) => {
                return Err("the binding fills a body, and the source declares none".into());
            }
            (Some((_, true)), None) => {
                return Err("the source requires a body, and the binding does not fill it".into());
            }
            (Some((_, false)), None) => self.lose("a body"),
            (None, None) if plain("media").is_some() => {
                return Err("the binding selects media for an undeclared request body".into());
            }
            (None, None) => {}
        }
        if let Ok(names) = fields(&self.place.path) {
            let missing = |name: &&str| !self.place.path_members.iter().any(|it| it.wire == *name);
            if let Some(name) = names.iter().copied().find(missing) {
                return Err(format!("the binding does not fill {{{name}}} of the path"));
            }
        }
        if let Some(entry) = self.place.path_members.iter().find(|entry| {
            fields(&self.place.path).is_ok_and(|names| !names.contains(&&*entry.wire))
        }) {
            return Err(format!("the path has no field {{{}}}", entry.wire));
        }

        let security = asked
            .target
            .get("security")
            .or_else(|| root.get("security"));
        let security = security.cloned().unwrap_or_else(|| json!([]));
        let references = asked.edition == Edition::V32;
        let unusable = |name: &str| match &whole {
            Some(whole) => Some(format!("{whole} is the whole query of every request")),
            None => fixed(name).then(|| "the path fixes another value there".to_owned()),
        };
        let mut keys = security::keys(&root, &security, &mapped, unusable, references)?;
        self.notes.append(&mut keys.notes);
        if let Some(scheme) = &keys.whole_cookie {
            self.release(&format!(
                "the key of the security scheme {scheme}, which is the whole Cookie header,"
            ));
        }

        answers.head = head;
        answers.unauthorized =
            security::unauthorized(&root, &security, unusable, &literal, references);
        // Whether a 401 is among them depends on the logins.
        for (what, schema) in answers.outcomes() {
            self.compare(what, true, false, Ok(schema), Ok(self.output()));
        }

        let mut refusals = vec![400];
        if self.place.negotiates() {
            refusals.push(406);
        }
        if self.place.body != Some(Body::Nothing) {
            refusals.push(415);
        }
        let gives = match self.output() {
            Value::Bool(false) => (false, true),
            _ if self
                .asked
                .document
                .operation(asked.operation)
                .is_some_and(|it| it.output().is_some()) =>
            {
                (true, false)
            }
            _ => (true, true),
        };
        self.notes.extend(answers.notes(&refusals, gives, &headers));
        let (reasons, notes) = answers.reasons(&refusals, self.source);
        self.notes.extend(notes);
        self.place.shape = Some(self.shape.clone());
        Ok((body_required, (answers, reasons), keys, security))
    }

    /// Compares each part of an answer with what the source says of it.
    fn results(&mut self, answers: &Answers, headers: &[(String, String)]) {
        let output = self.output();
        let shape = Shape::at(self.asked.document, self.output_at());
        if self.place.carries != Carries::Whole && !shape.object {
            let why = "the binding's output is a member map, and the operation's output is not said to be an object";
            self.wrong.push((Limit::Mapping, why.into()));
            return;
        }
        let own = match &self.place.carries {
            Carries::Member(member) => Some(member),
            _ => None,
        };
        let placed =
            |name: &String| own == Some(name) || headers.iter().any(|(_, member)| member == name);
        if matches!(self.place.carries, Carries::Member(_) | Carries::Nothing) {
            let left: Vec<_> = shape.required.iter().filter(|it| !placed(it)).collect();
            if !left.is_empty() {
                let names: Vec<_> = left.iter().map(|it| it.as_str()).collect();
                let why = format!(
                    "the output requires {}, which the binding's output does not take from any part of the answer, so no success could be answered",
                    names.join(", ")
                );
                self.wrong.push((Limit::Mapping, why));
            }
            let others = shape.members.keys();
            let others = others.filter(|it| !placed(it) && !shape.required.contains(*it));
            let mut others: Vec<_> = others.map(String::as_str).collect();
            if !shape.closed || shape.hidden.is_some() {
                others.push("a member that the output's schema does not name");
            }
            if !others.is_empty() {
                self.notes.push(format!(
                    "a result with {} cannot be answered after the call has run, as the binding's output takes it from no part of the answer",
                    others.join(" or ")
                ));
            }
        }
        if !headers.is_empty() {
            let names: Vec<_> = headers.iter().map(|(_, member)| &**member).collect();
            self.notes.push(format!(
                "a result cannot be answered after the call has run if no header field can hold its {}, such as a text with a line end",
                names.join(" or ")
            ));
        }
        if let Carries::Member(member) = &self.place.carries {
            if !shape.members.contains_key(member) {
                let why =
                    format!("the output's schema does not name {member}, which is the content");
                self.wrong.push((Limit::Mapping, why));
                return;
            }
            if !shape.required.contains(member) {
                self.notes.push(format!(
                    "a result without {member} cannot be answered, as that is the content"
                ));
            }
        }
        let names: Vec<_> = headers.iter().map(|(_, member)| &**member).collect();
        let property = |member: &str| {
            let at = shape.stands_at.as_ref()?;
            let at = format!("{at}/properties/{}", token(member));
            self.own.root.pointer(&at).cloned()
        };
        let unclear = || "the members of the output cannot be told apart".to_owned();
        let content = match &self.place.carries {
            Carries::Whole => Ok(output),
            Carries::Rest => without(&self.own.root, &output, &names).ok_or_else(unclear),
            Carries::Member(member) => property(member).ok_or_else(unclear),
            Carries::Nothing => Err(unclear()),
        };
        let own: Vec<_> = names.iter().map(|it| property(it)).collect();
        for (what, schema) in answers.successes() {
            self.compare(what, true, false, Ok(schema), content.clone());
        }
        for ((field, member), own) in headers.iter().zip(own) {
            let Some(declared) = answers.header(field) else {
                self.notes.push(format!(
                    "the answer has the header {field} with {member}, which the source does not describe"
                ));
                continue;
            };
            if declared.required && !shape.required.contains(member) {
                self.wrong.push((
                    Limit::Mapping,
                    format!("the source requires the response header {field}, and the output can come without {member}"),
                ));
            }
            // The header is text, and the output has that text, whatever type the source reads.
            let text = declared.schema.as_ref();
            let text = text.filter(|it| types(&self.source.root, it) == Some(vec!["string"]));
            let what = format!("the response header {field}");
            match (text.cloned(), own) {
                (Some(text), Some(own)) => self.compare(what, true, true, Ok(text), Ok(own)),
                _ => self.notes.push(format!(
                    "{what}: the operation gives any text of {member}, and the source's own schema for it is not compared"
                )),
            }
        }
    }
    fn output_at(&self) -> String {
        format!("/operations/{}/output", token(self.asked.operation))
    }

    fn output(&self) -> Value {
        let operation = &self.own.root["operations"][self.asked.operation];
        operation
            .get("output")
            .cloned()
            .unwrap_or_else(|| json!({}))
    }

    /// Asks later whether both sides allow the same, and refuses now where no value fits both.
    fn compare(
        &mut self,
        what: String,
        answer: bool,
        text: bool,
        source: Result<Value, String>,
        own: Result<Value, String>,
    ) {
        if let (Ok(source), Ok(own)) = (&source, &own)
            && let Some((a, b)) = apart((&self.source.root, source), (&self.own.root, own), text)
        {
            let why = format!(
                "{what} is {a} in the source and {b} in the operation, which need different representations"
            );
            self.wrong.push((Limit::Mapping, why));
            return;
        }
        self.questions.push(Question {
            operation: self.asked.operation.to_owned(),
            what,
            answer,
            source: source.and_then(|it| self.source.add(it)),
            own: own.and_then(|it| self.own.add(it)),
        });
    }

    fn lose(&mut self, what: &str) {
        match self.asked.mount.accept.contains(&Loss::Parameters) {
            true => self.notes.push(format!(
                "accepted, callers cannot give {what}: a request that has it is refused, unless another note says otherwise"
            )),
            false => self.wrong.push((
                Limit::Mapping,
                format!(
                    "the source declares {what}, and the binding does not fill it. Accept Loss::Parameters to mount it"
                ),
            )),
        }
    }

    /// What the binding fills, from its member map or from the native request.
    fn wanted(&mut self, declared: &[Declared]) -> Result<(Vec<Wanted>, Option<Content>), String> {
        if let Some(at) = &self.shape.stands_at {
            for name in self.shape.members.keys() {
                let place = format!("{at}/properties/{}", token(name));
                self.stands.insert(name.clone(), place);
            }
        }
        let input = self.asked.data.get("input");
        let text = input.and_then(|it| it.as_str().map(|it| it.into_owned()));
        let native = match (input, text) {
            (None, _) => true,
            (_, Some(text)) => identity(&text).ok_or(
                "the binding's input is an expression, which cannot be turned round. A member map can",
            )?,
            _ => {
                let input = input.expect("not absent");
                return self.map(input);
            }
        };
        match native {
            true => Ok(self.native(declared)),
            false => Ok((vec![], Some(Content::Whole))),
        }
    }

    fn map(&mut self, map: JsonRef<'_>) -> Result<(Vec<Wanted>, Option<Content>), String> {
        let holds = |slot: JsonRef<'_>| -> Result<Holds, String> {
            if let Some(member) = slot.as_str() {
                return Ok(Holds::Member(member.into_owned()));
            }
            let mut members = slot
                .members()
                .ok_or("a slot is a member name or a constant")?;
            match (members.next(), members.next()) {
                (Some(one), None) if one.name.as_str().as_deref() == Some("const") => {
                    Ok(Holds::Constant(one.value.to_owned()))
                }
                _ => Err("a slot is a member name or a constant".into()),
            }
        };
        let (mut wanted, mut content) = (vec![], None);
        for group in map
            .members()
            .ok_or("the binding's input is no member map")?
        {
            let name = group.name.as_str().unwrap_or_default();
            let at = match &*name {
                "path" => "path",
                "query" => "query",
                "header" => "header",
                "cookie" => "cookie",
                "querystring" => "querystring",
                "body" => {
                    let rest = group.value.as_str().as_deref() == Some("*");
                    content = Some(match rest {
                        true => Content::Rest,
                        false => Content::One(holds(group.value)?),
                    });
                    continue;
                }
                _ => return Err(format!("the binding fills {name}, which is not read here")),
            };
            let slots = group.value.members();
            for slot in slots.ok_or_else(|| format!("{at} is no map of parameters"))? {
                wanted.push(Wanted {
                    at,
                    name: slot.name.as_str().unwrap_or_default().into_owned(),
                    holds: holds(slot.value)?,
                });
            }
        }
        Ok((wanted, content))
    }

    /// The input is the native request (OA31-041). Its members then stand one level lower.
    fn native(&mut self, declared: &[Declared]) -> (Vec<Wanted>, Option<Content>) {
        let outer = std::mem::take(&mut self.shape);
        let mut flat = Shape {
            object: outer.object,
            none: outer.none,
            closed: outer.closed,
            hidden: outer.hidden.clone(),
            stands_at: outer.stands_at.clone(),
            asks: outer.asks,
            native: true,
            ..Shape::default()
        };
        let mut native = Native {
            required: outer.required.iter().cloned().collect(),
            ..Native::default()
        };
        native.required.retain(|name| name != "body");
        self.stands.clear();
        for (group, member) in outer.members {
            let at = outer.stands_at.as_deref().unwrap_or_default();
            let at = format!("{at}/properties/{}", token(&group));
            let must = outer.required.contains(&group);
            if group == "body" {
                if must {
                    flat.required.insert(group.clone());
                }
                flat.members.insert(group.clone(), member);
                self.stands.insert(group.clone(), at);
                native.names.insert(group.clone(), (group, None));
                continue;
            }
            let inner = Shape::at(self.asked.document, at);
            if let Some(why) = inner.hidden {
                flat.hidden.get_or_insert(why);
            } else if !inner.object {
                flat.hidden
                    .get_or_insert(format!("{group} need not be an object"));
            }
            flat.closed &= inner.closed;
            for (name, member) in inner.members {
                let key = format!("{group}.{name}");
                if must && inner.required.contains(&name) {
                    flat.required.insert(key.clone());
                }
                flat.members.insert(key.clone(), member);
                let at = inner.stands_at.as_deref().unwrap_or_default();
                let at = format!("{at}/properties/{}", token(&name));
                self.stands.insert(key.clone(), at);
                native.names.insert(key, (group.clone(), Some(name)));
            }
            if !must {
                self.notes.push(format!(
                    "a caller's empty {group} arrives as left out, since both are sent alike"
                ));
            }
        }
        let find = |parameter: &Declared| {
            native.names.iter().find_map(|(key, (group, name))| {
                let name = name.as_deref()?;
                (group == parameter.at && same(parameter.at, name, &parameter.name))
                    .then(|| key.clone())
            })
        };
        let wanted = declared.iter().filter_map(|parameter| {
            Some(Wanted {
                at: parameter.at,
                name: parameter.name.clone(),
                holds: Holds::Member(find(parameter)?),
            })
        });
        let wanted = wanted.collect();
        let body = native.names.contains_key("body");
        self.back.native = Some(native);
        self.shape = flat;
        (
            wanted,
            body.then(|| Content::One(Holds::Member("body".into()))),
        )
    }

    /// The member's schema in the operation, if it is named there.
    fn schema(&self, member: &str) -> Value {
        let at = self.stands.get(member);
        let schema = at.and_then(|at| self.own.root.pointer(at));
        schema.cloned().unwrap_or_else(|| json!({}))
    }

    /// The name that a value of the binding's own is read under.
    fn make(&mut self, at: At, place: String, must: Must, is: Result<Member, String>) -> String {
        let mut member = place.clone();
        while self.shape.members.contains_key(&member) {
            member.push('\'');
        }
        let required = match &must {
            Must::Be(_) => true,
            Must::Agree { member, .. } => self.shape.required.contains(member),
        };
        if required {
            self.shape.required.insert(member.clone());
        }
        self.shape.members.insert(member.clone(), is);
        self.shape.made.push(member.clone());
        self.back.made.push(Made {
            member: member.clone(),
            at,
            place,
            must,
        });
        member
    }

    /// The name under which a member is read at one more place.
    fn place(&mut self, at: At, place: String, member: String) -> String {
        let mut placed = self.placed.iter();
        let Some((_, first)) = placed.find(|(name, _)| *name == member) else {
            self.placed.push((member.clone(), place));
            return member;
        };
        let first = first.clone();
        match self.shape.members.get(&member).cloned() {
            Some(is) => self.make(at, place, Must::Agree { member, first }, is),
            None => member,
        }
    }

    /// The source and the operation each say whether a value has to be there.
    fn demand(&mut self, what: &str, required: bool, member: &str) {
        let own = self.shape.required.contains(member);
        if required && !own {
            self.shape.required.insert(member.to_owned());
            self.shape.asks = true;
            self.notes.push(format!(
                "the source requires {what}, so nobody can call it without {member}, which the operation allows"
            ));
        } else if own && !required {
            self.notes.push(format!(
                "the source lets callers leave out {what}. The operation needs {member}, so such a request is refused"
            ));
        }
    }

    /// How nested values are written. The adapter asks for an entry also for a parameter that the
    /// binding does not fill (OA31-059), and such an entry changes no request.
    fn formats(&mut self, unfilled: &BTreeSet<String>, stated: Option<Value>) {
        let Some(stated) = stated else {
            return;
        };
        let names = match stated.as_object() {
            Some(all) if all.keys().all(|at| at == "query") => all
                .values()
                .map(Value::as_object)
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        let fits = names.is_some_and(|all| {
            all.iter()
                .flat_map(|it| it.keys())
                .all(|it| unfilled.contains(it))
        });
        if !fits {
            self.wrong.push((
                Limit::Package,
                "the binding states an arrayFormat, which is read here only for parameters in the query that the binding does not fill".into(),
            ));
        }
    }

    /// Only a login supplies this parameter, where the caller elects one that has it. An
    /// alternative without the key then leaves it empty, and cannot be sent if it is required.
    fn by_login(&mut self, parameter: &Declared) {
        if parameter.required
            && let Some((spot, _)) = spot(parameter.at)
        {
            self.needed.push((spot, parameter.name.clone()));
        }
    }

    /// Fills one parameter, and says whether anything is sent for it.
    fn slot(&mut self, parameter: &Declared, holds: Holds) -> Result<bool, String> {
        let (wire, object) = (&*parameter.name, &parameter.object);
        let at = match parameter.at {
            "path" => At::Path,
            "query" => At::Query,
            "header" => At::Header,
            "cookie" => At::Cookie,
            _ => At::Query,
        };
        let mut codec = Codec::stated(object, at, self.asked.edition)?;
        // JSON text says every value (OA31-063). Elsewhere some are sent as nothing.
        let text = codec.written != Written::Json;
        let place = format!("{wire} in the {}", parameter.at);
        let schema = Codec::schema(object).cloned();
        let member = match holds {
            Holds::Constant(constant) if text && blank(&constant) => {
                if parameter.is_key {
                    self.by_login(parameter);
                    return Ok(false);
                }
                if parameter.required {
                    return Err(
                        "the source requires it, and its constant is sent as nothing".into(),
                    );
                }
                self.leave_out(parameter);
                return Ok(false);
            }
            Holds::Constant(constant) => {
                if codec.reserved && triple(constant.view()) {
                    return Err("its constant has a percent sign with two hex digits, which allowReserved sends as it is, so another text arrives".into());
                }
                codec.reserved = false;
                let value = match text {
                    true => texts(&constant).ok_or(
                        "a constant there is a text, a number or a boolean, a list of one of them or an object of them",
                    )?,
                    false => Texts::Json,
                };
                let is = Member {
                    value,
                    blank: false,
                    gaps: false,
                };
                self.make(at, place, Must::Be(constant), Ok(is))
            }
            Holds::Member(member) => {
                self.demand(&place, parameter.required, &member);
                let own = self.schema(&member);
                let source = schema.clone().unwrap_or_else(|| json!({}));
                self.compare(place.clone(), false, text, Ok(source), Ok(own));
                self.place(at, place, member)
            }
        };
        if let Some(negative) = schema.as_ref().and_then(|it| it.get("not"))
            && at == At::Path
        {
            let texts = negative
                .get("enum")
                .and_then(Value::as_array)
                .filter(|_| negative.as_object().is_some_and(|it| it.len() == 1))
                .and_then(|it| it.iter().map(|it| it.as_str().map(str::to_owned)).collect());
            let texts: Option<Vec<_>> = texts;
            let texts = texts.ok_or("its schema excludes more than a list of texts")?;
            self.place.except.push((member.clone(), texts));
        }
        let entry = Entry::new(wire, &member, codec);
        match at {
            At::Path => self.place.path_members.push(entry),
            At::Query => self.place.query.push(entry),
            At::Cookie => self.place.cookie.push(entry),
            _ => self.place.header.push(entry),
        }
        Ok(true)
    }

    /// A declared parameter that the binding does not fill.
    fn unmapped(&mut self, parameter: Declared, whole_cookie: bool) {
        let what = format!("{} in the {}", parameter.name, parameter.at);
        let field = parameter.at == "header";
        let lower = parameter.name.to_ascii_lowercase();
        if field && matches!(&*lower, "accept" | "content-type" | "authorization") {
            // OpenAPI ignores a parameter of that name.
            return;
        }
        // The login supplies it, where the caller elects one that has it (OA31-098). No input
        // does, so what arrives there is the key.
        if parameter.is_key {
            self.by_login(&parameter);
            return;
        }
        let kind = field && matches!(&*lower, "accept-encoding" | "content-length");
        if parameter.required && !kind {
            self.wrong.push((
                Limit::Mapping,
                format!("the source requires {what}, and the binding does not fill it"),
            ));
            return;
        }
        if !parameter.comes_anyway() && !(whole_cookie && parameter.at == "cookie") {
            self.lose(&what);
        }
        self.leave_out(&parameter);
    }

    /// The whole Cookie header is somebody's text, and can hold every cookie.
    fn release(&mut self, whose: &str) {
        let cookies = self.absent.extract_if(.., |it| it.spot == Spot::Cookie);
        let names: Vec<_> = cookies.map(|it| it.name).collect();
        if !names.is_empty() {
            self.notes.push(format!(
                "{whose} can hold cookies that the source declares and the binding does not fill: {}. A request that has one is not refused, and the cookie is only a part of that text",
                names.join(", ")
            ));
        }
    }

    /// No request may have this parameter here.
    fn leave_out(&mut self, parameter: &Declared) {
        let Some((spot, at)) = spot(parameter.at) else {
            return;
        };
        if parameter.comes_anyway() {
            self.notes.push(format!(
                "the source declares {} in the {}, and the binding does not fill it. A request can have it all the same, and it is not read",
                parameter.name, parameter.at
            ));
            return;
        }
        // The members of an object can each have a name of their own there.
        let codec = Codec::stated(&parameter.object, at, self.asked.edition).ok();
        let named = codec.filter(|it| it.apart() || it.written == Written::DeepObject);
        let schema = Codec::schema(&parameter.object).unwrap_or(&Value::Null);
        let root = &self.source.root;
        let written = named.map(|it| it.written);
        let one = unfilled(root, spot, &parameter.name, schema, written);
        if one.open && !one.deep {
            self.notes.push(format!(
                "{} in the {} can be an object with members which the source does not name. A cookie or a pair for one of them is not known as a part of it",
                parameter.name, parameter.at
            ));
        }
        self.absent.push(one);
    }

    fn body(
        &mut self,
        content: Content,
        required: bool,
        written: Representation,
        schema: Option<Value>,
    ) {
        let what = "the body".to_owned();
        let own = match &content {
            Content::Whole => {
                let operation = &self.own.root["operations"][self.asked.operation];
                Ok(operation.get("input").cloned().unwrap_or_else(|| json!({})))
            }
            Content::Rest => {
                let input = self.own.root["operations"][self.asked.operation].get("input");
                let placed: Vec<_> = self.placed.iter().map(|(name, _)| &**name).collect();
                match input {
                    None => Ok(json!({})),
                    Some(input) if placed.is_empty() => Ok(input.clone()),
                    Some(input) => without(&self.own.root, input, &placed).ok_or_else(|| {
                        "some members of the input stand elsewhere, and its schema says more than which members there are".into()
                    }),
                }
            }
            Content::One(Holds::Member(member)) => Ok(self.schema(member)),
            Content::One(Holds::Constant(_)) => Err(String::new()),
        };
        // The raw bytes of a binary body have no schema to compare.
        if !matches!(content, Content::One(Holds::Constant(_))) && written != Representation::Binary
        {
            let source = schema.unwrap_or_else(|| json!({}));
            self.compare(what.clone(), false, false, Ok(source), own);
        }
        self.place.body = Some(match content {
            Content::Whole => Body::Whole,
            Content::Rest => {
                // A body that has to be there says something in every request.
                self.shape.asks |= required;
                Body::Rest
            }
            Content::One(Holds::Member(member)) => {
                self.demand(&what, required, &member);
                Body::Member(self.place(At::Body, what, member))
            }
            Content::One(Holds::Constant(constant)) => {
                let is = Err("it is the body".to_owned());
                Body::Member(self.make(At::Body, what, Must::Be(constant), is))
            }
        });
    }
}

fn spot(at: &str) -> Option<(Spot, At)> {
    Some(match at {
        "query" => (Spot::Query, At::Query),
        "querystring" => (Spot::Whole, At::Query),
        "header" => (Spot::Header, At::Header),
        "cookie" => (Spot::Cookie, At::Cookie),
        _ => return None,
    })
}

/// The decoded names of the pairs that a Paths key fixes.
fn literal(tail: &str) -> BTreeSet<String> {
    let query = tail.split('#').next().and_then(|it| it.strip_prefix('?'));
    let pairs = query.unwrap_or_default().split('&');
    let pairs = pairs.map(|pair| pair.split_once('=').unwrap_or((pair, "")));
    pairs
        .filter(|(_, value)| !value.contains('{'))
        .filter_map(|(name, _)| query_text(name))
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether a text in it has a percent sign with two hex digits.
fn triple(value: JsonRef<'_>) -> bool {
    let one = |text: &str| {
        text.split('%').skip(1).any(|it| {
            let two = it.as_bytes().get(..2);
            two.is_some_and(|two| two.iter().all(u8::is_ascii_hexdigit))
        })
    };
    if let Some(text) = value.as_str() {
        return one(&text);
    }
    let mut members = value.members().into_iter().flatten();
    value.elements().into_iter().flatten().any(triple)
        || members.any(|it| it.name.as_str().is_some_and(|name| one(&name)) || triple(it.value))
}

/// The type of a constant, as far as texts can hold it.
fn texts(constant: &JsonValue) -> Option<Texts> {
    let scalar = |it: JsonRef<'_>| match it.kind() {
        JsonKind::String => Some(Scalar::String),
        JsonKind::Number => Some(Scalar::Number),
        JsonKind::Boolean => Some(Scalar::Boolean),
        _ => None,
    };
    if let Some(members) = constant.view().members() {
        let fields = members.map(|it| Some((it.name.as_str()?.into_owned(), scalar(it.value)?)));
        return Some(Texts::Object(Keys {
            fields: fields.collect::<Option<_>>()?,
            others: None,
            closed: true,
        }));
    }
    let Some(items) = constant.view().elements() else {
        return scalar(constant.view()).map(Texts::One);
    };
    let mut kinds = items.map(scalar);
    let first = kinds.next()??;
    kinds
        .all(|it| it == Some(first))
        .then_some(Texts::List(first))
}
