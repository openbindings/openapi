//! Whether the source and the operation allow the same values at one place.
use crate::{schemas::token, text::decoded};
use openbindings::JsonValue;
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonLimits, Direction, SchemaInput, Verdict, compare,
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, rc::Rc};

/// References in a row, before following them is given up.
pub(super) const STEPS: usize = 32;

/// A value of the request or an answer that both sides describe.
pub(super) struct Question {
    pub operation: String,
    pub what: String,
    pub answer: bool,
    /// The name of each schema among those collected, or why it cannot be compared.
    pub source: Result<String, String>,
    pub own: Result<String, String>,
}

/// Schemas of one document, taken out of it so that they can be compared. What they refer to
/// comes along. A reference that is not followed here stays, and the comparison then fails.
pub(crate) struct Schemas {
    pub root: Rc<Value>,
    readable: bool,
    named: BTreeMap<String, String>,
    taken: Map<String, Value>,
}
impl Schemas {
    pub fn new(root: Value) -> Self {
        // The dialects of OpenAPI add annotations to 2020-12, and nothing that a value must meet.
        let dialect = root.get("jsonSchemaDialect").map(|it| it.as_str());
        let readable = dialect.is_none_or(|it| {
            it.is_some_and(|it| {
                it.trim_end_matches('#') == "https://json-schema.org/draft/2020-12/schema"
                    || it.starts_with("https://spec.openapis.org/oas/3.")
            })
        });
        Self {
            root: Rc::new(root),
            readable,
            named: BTreeMap::new(),
            taken: Map::new(),
        }
    }
    /// The same document, with nothing taken out of it.
    fn again(&self) -> Self {
        Self {
            root: Rc::clone(&self.root),
            readable: self.readable,
            named: BTreeMap::new(),
            taken: Map::new(),
        }
    }
    fn name(&mut self) -> String {
        let name = format!("s{}", self.taken.len());
        self.taken.insert(name.clone(), Value::Null);
        name
    }
    pub fn add(&mut self, schema: Value) -> Result<String, String> {
        if !self.readable {
            return Err("the source has a schema dialect of its own".into());
        }
        let first = self.name();
        let mut waiting = vec![(first.clone(), schema)];
        while let Some((name, mut schema)) = waiting.pop() {
            self.localize(&mut schema, false, &mut waiting);
            self.taken.insert(name, schema);
        }
        Ok(first)
    }
    /// `names` says that the members of this object are names, and not keywords.
    fn localize(&mut self, at: &mut Value, names: bool, waiting: &mut Vec<(String, Value)>) {
        let map = match at {
            Value::Array(items) => {
                for item in items {
                    self.localize(item, false, waiting);
                }
                return;
            }
            Value::Object(map) => map,
            _ => return,
        };
        if !names {
            // OAS calls each of them an annotation.
            for annotation in ["discriminator", "xml", "externalDocs", "example"] {
                map.remove(annotation);
            }
            if let Some(Value::String(target)) = map.get_mut("$ref")
                && let Some(pointer) = target.strip_prefix("#/").and_then(decoded)
                && let pointer = format!("/{pointer}")
                && let Some(schema) = inside(&self.root, &pointer)
            {
                let name = match self.named.get(&pointer) {
                    Some(name) => name.clone(),
                    None => {
                        let schema = schema.clone();
                        let name = self.name();
                        self.named.insert(pointer, name.clone());
                        waiting.push((name.clone(), schema));
                        name
                    }
                };
                *target = format!("#/schemas/{name}");
            }
        }
        for (key, value) in map.iter_mut() {
            match &**key {
                "const" | "enum" | "default" | "examples" if !names => {}
                "properties" | "patternProperties" | "$defs" | "dependentSchemas" if !names => {
                    self.localize(value, true, waiting)
                }
                _ => self.localize(value, false, waiting),
            }
        }
    }
    /// What the comparison reads, in the form of an OBI, where a schema refers to
    /// `#/schemas/<name>`.
    fn context(&self) -> Option<ComparisonContext> {
        let root = json!({"openbindings":"0.2.0","operations":{},"schemas":self.taken});
        Some(ComparisonContext::new(
            JsonValue::parse(root.to_string()).ok()?,
        ))
    }
}

/// What stands at a pointer, unless a schema on the way has an `$id`, from where its
/// references start.
pub(super) fn inside<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut at = root;
    for (depth, part) in pointer.split('/').enumerate() {
        match depth {
            0 if part.is_empty() => continue,
            0 => return None,
            _ if at.get("$id").is_some() => return None,
            _ => {}
        }
        at = at.pointer(&format!("/{part}"))?;
    }
    Some(at)
}

/// Follows a schema's references in its document, where nothing stands beside them.
fn followed<'a>(root: &'a Value, mut schema: &'a Value) -> &'a Value {
    for _ in 0..STEPS {
        let Some(target) = schema.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let pointer = target.strip_prefix('#').and_then(decoded);
        match pointer.and_then(|pointer| inside(root, &pointer)) {
            Some(next) if schema.get("type").is_none() => schema = next,
            _ => break,
        }
    }
    schema
}

/// The types that a schema states.
pub(super) fn types<'a>(root: &'a Value, schema: &'a Value) -> Option<Vec<&'a str>> {
    match followed(root, schema).get("type")? {
        Value::String(one) => Some(vec![one]),
        Value::Array(all) => all.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

fn items<'a>(root: &'a Value, schema: &'a Value) -> Option<&'a Value> {
    followed(root, schema).get("items")
}

/// The types on both sides where no value has one of each, for a value or for the items of a
/// list. An integer is a number too. `text` says that no `null` can be sent there.
pub(super) fn apart<'a>(
    source: (&'a Value, &'a Value),
    own: (&'a Value, &'a Value),
    text: bool,
) -> Option<(String, String)> {
    let mut sides = (source, own);
    let mut list = "";
    for _ in 0..2 {
        let ((root, schema), (own_root, own_schema)) = sides;
        let (a, b) = (types(root, schema)?, types(own_root, own_schema)?);
        let number = |it: &str| matches!(it, "integer" | "number");
        let both = |a: &str, b: &str| a == b || (number(a) && number(b));
        let shared: Vec<_> = a
            .iter()
            .filter(|a| !(text && **a == "null") && b.iter().any(|b| both(a, b)))
            .collect();
        match &*shared {
            [] => {
                return Some((
                    list.to_owned() + &a.join(" or "),
                    list.to_owned() + &b.join(" or "),
                ));
            }
            [one] if **one == "array" => {
                sides = (
                    (root, items(root, schema)?),
                    (own_root, items(own_root, own_schema)?),
                );
                list = "a list of ";
            }
            _ => return None,
        }
    }
    None
}

/// The input's schema without the members that have places of their own, where taking them out
/// leaves its meaning clear.
pub(super) fn without(root: &Value, schema: &Value, members: &[&str]) -> Option<Value> {
    let mut rest = followed(root, schema).clone();
    let map = rest.as_object_mut()?;
    if map.keys().any(|key| {
        !matches!(
            &**key,
            "type" | "properties" | "required" | "additionalProperties" | "title" | "description"
        )
    }) {
        return None;
    }
    if let Some(Value::Array(required)) = map.get_mut("required") {
        required.retain(|name| name.as_str().is_none_or(|name| !members.contains(&name)));
    }
    if let Some(Value::Object(properties)) = map.get_mut("properties") {
        properties.retain(|name, _| !members.contains(&&**name));
    }
    Some(rest)
}

/// Whether every value of `written`, which refers to nothing, is certainly one of a schema in
/// this document.
pub(crate) fn holds(document: &Schemas, schema: &Value, written: Value) -> bool {
    let mut both = document.again();
    let names = both
        .add(schema.clone())
        .and_then(|a| Ok((a, both.add(written)?)));
    let (Ok((theirs, ours)), Some(context)) = (names, both.context()) else {
        return false;
    };
    let (theirs, ours) = (input(&context, &theirs), input(&context, &ours));
    let answer = compare(Direction::Output, &theirs, &ours, &limits());
    answer.is_ok_and(|it| it.verdict() == Verdict::Compatible)
}
fn limits() -> ComparisonLimits {
    let mut limits = ComparisonLimits::default();
    limits.max_work = Some(1_000_000);
    limits
}
fn input(context: &ComparisonContext, name: &str) -> SchemaInput {
    let schema = context.document().at(&format!("/schemas/{}", token(name)));
    context.schema(schema.expect("collected").to_owned())
}

/// One note for each way in which the two sides differ, or for not knowing it. `None` stands
/// for no difference.
pub(super) fn judge(questions: &[Question], source: &Schemas, own: &Schemas) -> Vec<String> {
    let mut notes = Vec::new();
    if questions.is_empty() {
        return notes;
    }
    let contexts = source.context().zip(own.context());
    let limits = limits();
    for question in questions {
        let mut say =
            |what: String| notes.push(format!("{}: {}: {what}", question.operation, question.what));
        let unknown = |why: &str| {
            format!(
                "it cannot be told whether the source and the operation allow the same values: {why}"
            )
        };
        let (names, contexts) = match (&question.source, &question.own, &contexts) {
            (Err(why), ..) | (_, Err(why), _) => {
                say(unknown(why));
                continue;
            }
            (_, _, None) => {
                say(unknown("the schemas are too large to compare"));
                continue;
            }
            (Ok(a), Ok(b), Some(contexts)) => ((a, b), contexts),
        };
        let (theirs, ours) = (input(&contexts.0, names.0), input(&contexts.1, names.1));
        // The operation takes what the source lets a caller send, and the other way round. An
        // answer only has to be one that the source describes.
        let wide = "the operation's schema allows values that the source does not describe";
        let asked = match question.answer {
            true => vec![(Direction::Output, &theirs, &ours, wide)],
            false => vec![
                (
                    Direction::Input,
                    &theirs,
                    &ours,
                    "the source allows values that the operation's schema refuses",
                ),
                (Direction::Input, &ours, &theirs, wide),
            ],
        };
        let mut open = None;
        for (direction, target, candidate, differs) in asked {
            match compare(direction, target, candidate, &limits) {
                Ok(answer) => match (answer.verdict(), answer.finding()) {
                    (Verdict::Compatible, _) => {}
                    (Verdict::Incompatible, Some(keyword)) => say(format!("{differs} ({keyword})")),
                    (Verdict::Incompatible, None) => say(differs.to_owned()),
                    (_, Some(keyword)) => open = Some(format!("{keyword} is not compared")),
                    (_, None) => open = Some("the schemas are not compared in full".into()),
                },
                Err(why) => open = Some(why.to_string()),
            }
        }
        if let Some(why) = open {
            say(unknown(&why));
        }
    }
    notes
}
