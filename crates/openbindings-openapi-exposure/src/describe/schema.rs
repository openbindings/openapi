//! The operations' own schemas, as an OpenAPI document holds them.
use super::{Half, Writer};
use crate::{
    Exposed, Limit, Unfit,
    schemas::{component, exact, home, reference, token, untoken},
    split::Split,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

impl Writer<'_> {
    /// A copy of a schema for the OpenAPI document, and nothing where none is stated. What it
    /// refers to becomes a component. A schema that cannot be copied is refused.
    pub(super) fn schema(&mut self, pointer: &str, what: &str) -> Option<Value> {
        self.source.value().at(pointer)?;
        for lead in self.schemas.below(pointer) {
            self.components.extend(
                lead.to
                    .as_deref()
                    .and_then(home)
                    .map(|(home, _)| home.into()),
            );
        }
        let Some(copy) = exact(&self.moved, pointer) else {
            let why = format!("{what} has a part that cannot be copied exactly");
            self.wrong.push(Unfit::all(Limit::Package, why));
            return None;
        };
        // An `$id` names one schema, and what stands in it is read relative to it. So it is
        // written once, whole, and used from there.
        let named = names_itself(&copy) || self.inside_named(pointer);
        match home(pointer).filter(|_| named) {
            Some((home, rest)) => {
                self.components.insert(home.to_owned());
                Some(json!({"$ref": reference(home, rest)}))
            }
            None => Some(copy),
        }
    }
    /// Whether a schema around this place has an `$id`.
    fn inside_named(&self, pointer: &str) -> bool {
        let ends = pointer.match_indices('/').skip(1).map(|(end, _)| end);
        let named = |end: usize| {
            let around = self.source.value().at(&pointer[..end]);
            around.is_some_and(|it| it.get("$id").is_some_and(|id| id.as_str().is_some()))
        };
        ends.into_iter().any(named)
    }

    /// Every schema that another one uses, under its name among the components.
    pub(super) fn shared(&mut self) -> BTreeMap<String, Value> {
        let mut ahead: Vec<_> = self.components.iter().cloned().collect();
        while let Some(at) = ahead.pop() {
            let leads = self
                .schemas
                .below(&at)
                .filter_map(|lead| lead.to.as_deref());
            for (home, _) in leads.filter_map(home) {
                if self.components.insert(home.to_owned()) {
                    ahead.push(home.to_owned());
                }
            }
        }
        let (mut all, mut owners) = (BTreeMap::new(), BTreeMap::<String, &String>::new());
        for at in &self.components {
            let (name, old) = (component(at), untoken(at));
            if let Some(other) = owners.insert(name.clone(), at) {
                let why = format!(
                    "the schemas at {other} and {at} would both have the name {name} in the OpenAPI document, as OpenAPI allows only letters, digits, ., _ and - there. Rename one of them"
                );
                self.wrong.push(Unfit::all(Limit::OpenApi, why));
            }
            if let Some(old) = old.strip_prefix("/schemas/").filter(|old| *old != name) {
                self.notes.push(format!(
                    "the schema {old} has the name {name} in the OpenAPI document, as OpenAPI allows only letters, digits, ., _ and - there"
                ));
            }
            match exact(&self.moved, at) {
                Some(copy) => {
                    all.insert(name, copy);
                }
                None => {
                    let why =
                        format!("the schema at {at} has a part that cannot be copied exactly");
                    self.wrong.push(Unfit::all(Limit::Package, why));
                }
            }
        }
        all
    }

    /// One member's own schema, with what the whole says of that member elsewhere.
    pub(super) fn member(&mut self, one: &Exposed, half: Half, member: &str) -> Option<Value> {
        let own = format!("{}/properties/{}", half.stands(one)?, token(member));
        let own = self.schema(&own, &format!("{}: {member}", one.key));
        let more = self.split(one, half).and_then(|it| it.members.get(member));
        let Some(more) = more.cloned() else {
            return own;
        };
        // The type stays in sight for readers that do not look into `allOf`.
        let mut whole = json!({});
        if let Some(name) = own.as_ref().and_then(|own| own.get("type")) {
            whole["type"] = name.clone();
        }
        whole["allOf"] = own.into_iter().chain(more).collect();
        Some(whole)
    }
    /// What each part of a message says of its value, where the members stand in several.
    fn split(&mut self, one: &Exposed, half: Half) -> Option<&Split> {
        let placed = half.placed(one)?;
        let key = (one.binding.clone(), half);
        if !self.splits.contains_key(&key) {
            let document = self.document;
            let what = format!("{}: the {}", one.key, half.name());
            let split = placed.split(document, &mut |at| self.schema(at, &what));
            self.splits.insert(key.clone(), split);
        }
        self.splits.get(&key)
    }
    /// Names the texts of the whole value, which would be wrong for one part of it.
    pub(super) fn annotations(&mut self, one: &Exposed, half: Half) {
        let said = self.split(one, half).map(|it| it.said.iter().cloned());
        let said: Vec<_> = said.into_iter().flatten().collect();
        if !said.is_empty() {
            self.notes.push(format!(
                "{}: the {}'s {} is in the OBI and not in the OpenAPI document, as the members stand in places of their own",
                one.key,
                half.name(),
                said.join(", ")
            ));
        }
    }

    /// The value without the members that have a place of their own.
    pub(super) fn rest(&mut self, one: &Exposed, half: Half) -> Value {
        let body = self.split(one, half).map(|it| it.body.clone());
        let mut rest = Value::Object(body.unwrap_or_default());
        // Even an omitted parameter or header reserves its member. A closed body
        // already excludes it by leaving it out of properties.
        if rest["additionalProperties"] != false || rest.get("patternProperties").is_some() {
            let apart = half.placed(one).into_iter();
            for member in apart.flat_map(|it| it.members.keys()) {
                rest["properties"][member] = false.into();
            }
        }
        rest
    }
}

/// Whether a schema in this one could have an `$id`.
fn names_itself(schema: &Value) -> bool {
    match schema {
        Value::Object(all) => {
            all.get("$id").is_some_and(Value::is_string) || all.values().any(names_itself)
        }
        Value::Array(all) => all.iter().any(names_itself),
        _ => false,
    }
}
