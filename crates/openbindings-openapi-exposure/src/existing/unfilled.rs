//! The names in a request that belong to a parameter which the binding does not fill.
use super::compare::{STEPS, inside};
use crate::{
    exposed::Slot,
    parameters::Written,
    text::{Texts, decoded},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Where a parameter stands that callers never send here.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Spot {
    Query,
    /// The whole query, without a name.
    Whole,
    Header,
    Cookie,
}

/// A declared parameter that no request may have here.
pub(super) struct Unfilled {
    pub spot: Spot,
    pub name: String,
    /// The names of its members, where each has a pair of its own.
    pub members: BTreeSet<String>,
    /// Its schema allows members with other names.
    pub open: bool,
    /// Its members have names like `name[member]`.
    pub deep: bool,
    /// Callers can send its own name, as for every value that is no such object.
    pub plain: bool,
}
impl Unfilled {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&*self.name).chain(self.members.iter().map(String::as_str))
    }
    /// Whether a caller can send this name for it.
    fn sends(&self, name: &str) -> bool {
        let other = match name.strip_prefix(&*self.name) {
            Some(rest) => !self.deep || rest.starts_with('['),
            None => !self.deep,
        };
        (self.plain && name == self.name) || self.members.contains(name) || (self.open && other)
    }

    /// The names that can belong to it and are read for this place of the binding.
    pub fn crossing(&self, slot: &Slot) -> Vec<String> {
        let deep = slot.codec.written == Written::DeepObject;
        let keys = match &slot.value {
            Texts::Object(keys) if deep || slot.codec.apart() => Some(keys),
            _ => None,
        };
        let inner = |name: &str| format!("{}[{name}]", slot.wire);
        let reads = |name: &str| {
            let member = name.strip_prefix(&*slot.wire);
            let member = member.and_then(|it| it.strip_prefix('[')?.strip_suffix(']'));
            let known = match (keys, member) {
                (Some(keys), Some(member)) if deep => keys.scalar(member).is_some(),
                _ => true,
            };
            known && slot.takes(name)
        };
        let mut names = self.members.clone();
        names.extend(self.plain.then(|| self.name.clone()));
        match keys {
            Some(keys) if deep => names.extend(keys.fields.keys().map(|it| inner(it))),
            Some(keys) => names.extend(keys.fields.keys().cloned()),
            None => _ = names.insert(slot.wire.clone()),
        }
        // These stand for the names that neither of the two states. The first one says it all.
        let others = [
            "any other name".into(),
            inner("..."),
            format!("{}[...]", self.name),
        ];
        let both = |name: &String| self.sends(name) && reads(name);
        let other = others.into_iter().find(both);
        names.into_iter().filter(both).chain(other).collect()
    }
}

/// How a schema tells its shapes. Where several stand together, the clearest words decide.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Told {
    /// It says nothing of them.
    Nothing,
    /// By words that only matter for one shape, such as `properties`, or it cannot be read.
    Hint,
    /// By a type or by values.
    Type,
}

const OBJECT: u8 = 1;
const ARRAY: u8 = 2;
const ALL: u8 = 31;
/// What the declared shapes of a value allow (OA31-059). `null` is none of them.
#[derive(Clone, Copy)]
struct Shapes {
    told: Told,
    /// The types, each as a bit.
    types: u8,
    /// Members with other names than those found.
    open: bool,
    /// Such members come from more than silence, and `unevaluatedProperties` leaves them in.
    wild: bool,
}
const ANY: Shapes = Shapes {
    told: Told::Hint,
    types: ALL,
    open: true,
    wild: true,
};
impl Shapes {
    fn object(self) -> bool {
        self.types & OBJECT != 0
    }
    /// Anything else.
    fn plain(self) -> bool {
        self.types & !OBJECT != 0
    }
    fn and(self, other: Self) -> Self {
        let (more, less) = match self.told < other.told {
            true => (other, self),
            false => (self, other),
        };
        // Types have to hold together. Of two hints either can be meant.
        let types = match more.told {
            _ if less.told < more.told => more.types,
            Told::Type => more.types & less.types,
            _ => more.types | less.types,
        };
        Self {
            told: more.told,
            types,
            open: self.open && other.open,
            wild: self.wild || other.wild,
        }
    }
    fn or(self, other: Self) -> Self {
        Self {
            told: self.told.max(other.told),
            types: self.types | other.types,
            open: (self.object() && self.open) || (other.object() && other.open),
            wild: self.wild || other.wild,
        }
    }
}

/// These types, each as a bit.
fn of<'t>(types: impl IntoIterator<Item = &'t str>) -> u8 {
    let types = types.into_iter().map(|one| match one {
        "null" => 0,
        "object" => OBJECT,
        "array" => ARRAY,
        "boolean" => 4,
        "integer" | "number" => 8,
        "string" => 16,
        _ => ALL & !OBJECT,
    });
    types.fold(0, |all, one| all | one)
}
fn is(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Object(_) => "object",
        Value::Array(_) => "array",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
    }
}

/// Reads the shapes that a schema declares, through its references and combinations. What it
/// cannot read, or not that deep, can be anything. Each schema is read once.
struct Reader<'a> {
    root: &'a Value,
    /// By the place in memory. `None` is one that is being read, as in a circle.
    read: BTreeMap<usize, Option<Shapes>>,
    /// The members that any of them names.
    members: BTreeSet<String>,
    /// A circle was met. What was read on the way round it is only a part.
    circle: bool,
}
impl<'a> Reader<'a> {
    fn shapes(&mut self, schema: &'a Value, depth: usize) -> Option<Shapes> {
        let place = std::ptr::from_ref(schema) as usize;
        if let Some(before) = self.read.get(&place) {
            self.circle |= before.is_none();
            return *before;
        }
        self.read.insert(place, None);
        let found = match schema {
            Value::Bool(false) => Shapes {
                told: Told::Type,
                types: 0,
                open: false,
                wild: false,
            },
            Value::Object(_) if depth < STEPS => {
                let found = self.object(schema, depth + 1);
                let whole = found.filter(|_| !self.circle).unwrap_or(ANY);
                self.read.insert(place, Some(whole));
                return found;
            }
            _ => ANY,
        };
        self.read.insert(place, Some(found));
        Some(found)
    }
    /// `None` for one that only leads back into a circle, and so adds nothing.
    fn object(&mut self, schema: &'a Value, depth: usize) -> Option<Shapes> {
        let has = |name: &str| schema.get(name).is_some();
        let properties = schema.get("properties").and_then(Value::as_object);
        let names = properties.into_iter().flatten().map(|(name, _)| name);
        self.members.extend(names.cloned());
        let stated = match (&schema["type"], &schema["enum"], schema.get("const")) {
            (Value::String(one), ..) => Some(of([&**one])),
            (Value::Array(types), ..) => Some(of(types.iter().filter_map(Value::as_str))),
            (_, Value::Array(values), _) => Some(of(values.iter().map(is))),
            (.., Some(value)) => Some(of([is(value)])),
            _ => None,
        };
        let patterns = has("patternProperties");
        let others = schema.get("additionalProperties");
        let inner = schema.get("unevaluatedProperties");
        let object = properties.is_some() || patterns || others.is_some();
        let hinted = (u8::from(object) * OBJECT) | (u8::from(has("items")) * ARRAY);
        let (told, types) = match (stated, hinted) {
            (Some(stated), _) => (Told::Type, stated),
            (None, 0) => (Told::Nothing, ALL),
            (None, hinted) => (Told::Hint, hinted),
        };
        let mut found = Shapes {
            told,
            types,
            open: patterns || others.is_none_or(|it| *it != false),
            // An inner `unevaluatedProperties` leaves nothing for an outer one.
            wild: patterns
                || others.is_some_and(|it| *it != false)
                || inner.is_some_and(|it| *it != false)
                || has("if")
                || has("dependentSchemas"),
        };
        // References start from an `$id`, and are then not looked for here.
        let own = has("$id");
        let elsewhere = own && ["$ref", "allOf", "anyOf", "oneOf"].into_iter().any(has);
        if elsewhere || has("$dynamicRef") {
            found = found.and(ANY);
        }
        if !own && !self.combine(schema, depth, &mut found) && told == Told::Nothing {
            return None;
        }
        found.open &= inner.is_none_or(|it| *it != false) || found.wild;
        Some(found)
    }
    /// Adds what a schema says through others. `false` if it has such, and all of them only
    /// lead back into a circle.
    fn combine(&mut self, schema: &'a Value, depth: usize, found: &mut Shapes) -> bool {
        let (mut some, mut none) = (false, false);
        let mut and = |next: Option<Shapes>| match next {
            Some(next) => {
                some = true;
                *found = found.and(next);
            }
            None => none = true,
        };
        if let Some(target) = schema.get("$ref").and_then(Value::as_str) {
            let pointer = target.strip_prefix('#').and_then(decoded);
            let next = pointer.and_then(|pointer| inside(self.root, &pointer));
            and(next.map_or(Some(ANY), |next| self.shapes(next, depth)));
        }
        for one in schema["allOf"].as_array().into_iter().flatten() {
            and(self.shapes(one, depth));
        }
        for name in ["anyOf", "oneOf"] {
            let all = schema[name].as_array().filter(|all| !all.is_empty());
            let Some(all) = all else {
                continue;
            };
            let mut either = None;
            for one in all {
                let next = self.shapes(one, depth);
                either = match (either, next) {
                    (Some(either), Some(next)) => Some(Shapes::or(either, next)),
                    (either, next) => either.or(next),
                };
            }
            and(either);
        }
        some || !none
    }
}

/// The parameter with this schema. `written` says how its members are written, where they have
/// pairs of their own.
pub(super) fn unfilled(
    root: &Value,
    spot: Spot,
    name: &str,
    schema: &Value,
    written: Option<Written>,
) -> Unfilled {
    let mut reader = Reader {
        root,
        read: BTreeMap::new(),
        members: BTreeSet::new(),
        circle: false,
    };
    let shapes = written.map(|_| reader.shapes(schema, 0).unwrap_or(ANY));
    let shapes = shapes.filter(|it| it.object());
    let deep = written == Some(Written::DeepObject);
    let members = reader.members.into_iter().filter(|_| shapes.is_some());
    let members = members.map(|member| match deep {
        true => format!("{name}[{member}]"),
        false => member,
    });
    Unfilled {
        spot,
        name: name.to_owned(),
        members: members.collect(),
        open: shapes.is_some_and(|it| it.open),
        deep,
        plain: shapes.is_none_or(Shapes::plain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(schemas: &Value, schema: Value) -> Unfilled {
        let root = json!({"components":{"schemas":schemas}});
        unfilled(&root, Spot::Query, "it", &schema, Some(Written::Form))
    }
    fn named(name: usize) -> Value {
        json!({"$ref":format!("#/components/schemas/{name}")})
    }
    fn members(one: &Unfilled) -> Vec<&str> {
        one.members.iter().map(String::as_str).collect()
    }

    #[test]
    fn a_circle_ends_and_keeps_what_it_reaches() {
        let end = json!({"type":"object","properties":{"n":{}},"additionalProperties":false});
        // Whoever comes back to a part of a circle does not take it for the whole.
        let part = json!([
            {"allOf":[named(1),named(2)]},
            {"anyOf":[named(2),end]},
            {"anyOf":[named(1),{"type":"string"}]}
        ]);
        let one = read(&schemas_by_number(part), named(0));
        assert_eq!(members(&one), ["n"]);
        for schemas in [
            json!([{"anyOf":[named(0),end]}]),
            json!([{"allOf":[named(1),end]},{"allOf":[named(0)]}]),
        ] {
            let one = read(&schemas_by_number(schemas), named(0));
            assert_eq!(
                (members(&one), one.open, one.plain),
                (vec!["n"], false, false)
            );
        }
        // Nothing but a circle says nothing, and neither does one with a way out that cannot be read.
        let away = json!({"$ref":"https://else.example/s.json"});
        for schemas in [
            json!([named(0)]),
            json!([named(1),{"allOf":[named(0)]}]),
            json!([named(1),{"anyOf":[named(0),away]}]),
            json!([named(1),{"oneOf":[away,named(0)]}]),
        ] {
            let one = read(&schemas_by_number(schemas), named(0));
            assert!(one.open && one.plain && one.members.is_empty());
        }
    }
    fn schemas_by_number(list: Value) -> Value {
        let list = list.as_array().unwrap().iter().enumerate();
        list.map(|(at, it)| (at.to_string(), it.clone())).collect()
    }

    #[test]
    fn a_chain_past_the_limit_and_what_cannot_be_followed_are_open() {
        let end = json!({"type":"object","properties":{"n":{}},"additionalProperties":false});
        let chain = |steps: usize| {
            let mut all: Vec<_> = (1..steps).map(named).collect();
            all.push(end.clone());
            read(&schemas_by_number(all.into()), named(0))
        };
        // The schema itself is the first that is read.
        let last = chain(STEPS - 1);
        assert_eq!(
            (members(&last), last.open, last.plain),
            (vec!["n"], false, false)
        );
        for steps in [STEPS, STEPS + 1, 20_000] {
            let beyond = chain(steps);
            assert!(members(&beyond).is_empty() && beyond.open && beyond.plain);
        }
        for schema in [
            json!({"$ref":"https://else.example/s.json"}),
            named(9),
            json!({"$id":"https://else.example/","$ref":"#/components/schemas/0"}),
            json!({}),
            json!(true),
        ] {
            let one = read(&json!({"0":end}), schema);
            assert!(one.open && one.plain);
        }
    }

    #[test]
    fn null_is_none_of_the_shapes() {
        for schema in [
            json!({"type":["object","null"]}),
            json!({"anyOf":[{"type":"object"},{"type":"null"}]}),
            json!({"oneOf":[{"properties":{}},{"const":null}]}),
        ] {
            let one = read(&json!({}), schema.clone());
            assert!(one.open && !one.plain, "{schema}");
        }
    }

    #[test]
    fn a_type_decides_over_words_for_one_shape() {
        let pair = json!({"type":"object","properties":{"n":{}},"additionalProperties":false});
        let list = json!({"items":{"type":"string"}});
        let named = json!({"properties":{"n":{}},"additionalProperties":false});
        let with = |one: &Value, name: &str, all: Value| {
            let mut one = one.clone();
            one[name] = all;
            one
        };
        for (schema, object, plain) in [
            (
                with(&list, "anyOf", json!([{"type":"array"},pair])),
                true,
                true,
            ),
            (with(&list, "allOf", json!([pair])), true, false),
            (with(&list, "allOf", json!([named])), true, true),
            (list, false, true),
            (
                with(
                    &named,
                    "anyOf",
                    json!([{"type":"string"},{"type":"object"}]),
                ),
                true,
                true,
            ),
            (
                with(&named, "oneOf", json!([{"type":"string"}])),
                false,
                true,
            ),
            (
                with(
                    &named,
                    "anyOf",
                    json!([{"required":["n"]},{"required":["m"]}]),
                ),
                true,
                false,
            ),
            (
                with(&named, "$ref", json!("https://else.example/s.json")),
                true,
                true,
            ),
            (named, true, false),
            (
                json!({"properties":{"n":{}},
                    "allOf":[{"type":["object","string"]},{"type":["object","array"]}]}),
                true,
                false,
            ),
            (
                json!({"properties":{"n":{}},
                    "allOf":[{"type":["object","string"]},{"type":["array","string"]}]}),
                false,
                true,
            ),
        ] {
            let one = read(&json!({}), schema.clone());
            assert_eq!(
                (!one.members.is_empty(), one.plain),
                (object, plain),
                "{schema}"
            );
        }
    }

    #[test]
    fn an_object_is_closed_only_where_no_other_member_fits() {
        let end = json!({"type":"object","properties":{"n":{}},"additionalProperties":false});
        let any = json!({"type":"object","properties":{"n":{}}});
        let schemas = json!({"0":end,"1":any});
        for (schema, open) in [
            (json!({"allOf":[named(0),named(1)]}), false),
            (json!({"anyOf":[named(0),named(1)]}), true),
            (json!({"oneOf":[named(0),{"type":"string"}]}), false),
            (
                json!({"allOf":[named(1)],"unevaluatedProperties":false}),
                false,
            ),
            (
                json!({"allOf":[named(9)],"unevaluatedProperties":false}),
                true,
            ),
            (
                json!({"type":"object","additionalProperties":{},"unevaluatedProperties":false}),
                true,
            ),
            (
                json!({"type":"object","patternProperties":{"^x":{}},"additionalProperties":false}),
                true,
            ),
            (
                json!({"allOf":[{"type":"object","unevaluatedProperties":{}}],"unevaluatedProperties":false}),
                true,
            ),
        ] {
            assert_eq!(read(&schemas, schema.clone()).open, open, "{schema}");
        }
    }

    #[test]
    fn a_schema_with_many_ways_to_it_is_read_once() {
        // Going every way would never end.
        let many = |at: usize| json!({"allOf":vec![named(at + 1); 30]});
        let mut all: Vec<_> = (0..STEPS / 2 - 1).map(many).collect();
        all.push(json!({"type":"string"}));
        let one = read(&schemas_by_number(all.into()), named(0));
        assert!(one.plain && !one.open && one.members.is_empty());
    }
}
