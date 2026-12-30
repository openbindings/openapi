//! An input object whose members stand in several parts of a request: what the schema of each
//! part can say of it, and what no part can.
use crate::{
    At, Limit,
    schemas::token,
    shape::{Shape, keywords},
};
use openbindings::{ConformantDocument, JsonRef};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The members with places of their own.
#[derive(Clone, Debug)]
pub(crate) struct Placed {
    /// Where the input's schema stands.
    pub input: String,
    /// Each such member, and whether every request has it.
    pub members: BTreeMap<String, bool>,
    /// Where each of them stands.
    pub spots: BTreeMap<String, At>,
    /// Every other member stands in the body. Without this, no other member can come.
    pub rest: bool,
    /// So many members an input always has.
    pub least: u64,
    /// So many it can have, if there is an end to them.
    pub most: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Split {
    /// The schema of the body that holds the other members.
    pub body: Map<String, Value>,
    /// What the input says of a member beside that member's own schema.
    pub members: BTreeMap<String, Vec<Value>>,
    /// Keywords that say something of several parts together, or that are not read here, and
    /// whose limit that is.
    pub lost: BTreeMap<String, Limit>,
    /// Texts and other annotations of the whole input.
    pub said: BTreeSet<String>,
}

/// Whether an object has a member.
#[derive(Clone, Copy, PartialEq)]
enum Has {
    Always,
    Maybe,
    Never,
}

/// Schemas that are looked at for one input. References can make a small text a large tree.
const LOOKS: usize = 20_000;
/// Schemas in schemas, also by reference. Each is a call on the stack, which must not run out.
const DEPTH: usize = 32;

/// Keywords that say nothing of an object, or that only other schemas use. A `$dynamicAnchor`
/// stands only in a schema with an `$id` (OBI-14), and none of those is looked into.
const NOTHING: [&str; 26] = [
    "$schema",
    "$comment",
    "$defs",
    "$anchor",
    "$vocabulary",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "contentEncoding",
    "contentMediaType",
    "contentSchema",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "items",
    "prefixItems",
    "contains",
    "minContains",
    "maxContains",
    "minItems",
    "maxItems",
    "uniqueItems",
    "unevaluatedItems",
];

impl Placed {
    /// An object of which every named member has a place of its own.
    pub fn apart(shape: &Shape) -> Option<Self> {
        let names = shape.members.keys();
        Some(Self {
            input: shape.stands_at.clone()?,
            members: names
                .map(|name| (name.clone(), shape.required.contains(name)))
                .collect(),
            spots: BTreeMap::new(),
            rest: false,
            least: shape.required.len() as u64,
            most: shape.closed.then_some(shape.members.len() as u64),
        })
    }
    /// Whether OpenAPI could describe these members as one object, which has a pair for each of
    /// them in the query or a cookie for each. This package does not.
    fn one_object<'n>(&self, names: impl Iterator<Item = &'n String>) -> bool {
        let mut spots = names.map(|name| self.spots.get(name));
        match spots.next() {
            Some(first @ Some(At::Query | At::Cookie)) => spots.all(|spot| spot == first),
            _ => false,
        }
    }
    /// `copy` gives what stands at a pointer as the description writes it.
    pub fn split(
        &self,
        document: &ConformantDocument,
        copy: &mut dyn FnMut(&str) -> Option<Value>,
    ) -> Split {
        let mut work = Work {
            document,
            placed: self,
            open: vec![self.input.clone()],
            left: LOOKS,
            depth: 0,
            losses: 0,
            told: BTreeSet::new(),
            watched: false,
            copy,
            found: Split::default(),
        };
        let part = work.part(&self.input, true);
        let mut found = work.found;
        match part {
            Some(Part {
                value: Value::Object(body),
                ..
            }) => found.body = body,
            _ => {
                found.lost.insert("schema".into(), Limit::Package);
            }
        }
        found
    }
    /// Whether no request without a body is an input, as far as this can be seen.
    pub fn needs_body(&self, document: &ConformantDocument) -> bool {
        let mut work = Work {
            document,
            placed: self,
            open: vec![self.input.clone()],
            left: LOOKS,
            depth: 0,
            losses: 0,
            told: BTreeSet::new(),
            watched: false,
            copy: &mut |_| None,
            found: Split::default(),
        };
        self.rest && work.truth(&self.input, true) == Some(false)
    }
}

/// One schema, said of the body alone.
struct Part {
    /// Nothing changed, so the schema can be copied as it stands. `value` is then not used,
    /// except for the input itself.
    same: bool,
    value: Value,
}

struct Work<'a, 'c> {
    document: &'a ConformantDocument,
    placed: &'a Placed,
    /// The references that led here.
    open: Vec<String>,
    left: usize,
    depth: usize,
    losses: usize,
    /// What `more` was told already.
    told: BTreeSet<(String, String)>,
    /// A schema around this one asks which members were looked at, so none that looks is left
    /// out, also where it always holds.
    watched: bool,
    copy: &'c mut dyn FnMut(&str) -> Option<Value>,
    found: Split,
}

/// What one schema becomes.
#[derive(Default)]
struct Draft {
    out: Map<String, Value>,
    more: Vec<Value>,
    changed: bool,
}

impl<'a> Work<'a, '_> {
    fn copy(&mut self, at: &str) -> Value {
        // Without a copy the description is refused, and says why.
        (self.copy)(at).unwrap_or(Value::Null)
    }
    fn at(&self, at: &str) -> Option<JsonRef<'a>> {
        self.document.value().at(at)
    }
    fn has(&self, name: &str, no_body: bool) -> Has {
        match self.placed.members.get(name) {
            Some(true) => Has::Always,
            Some(false) => Has::Maybe,
            None if self.placed.rest && !no_body => Has::Maybe,
            None => Has::Never,
        }
    }
    fn always(&self) -> u64 {
        self.placed.members.values().filter(|it| **it).count() as u64
    }
    /// A keyword that no part can say. Only where the input must meet it can it be left out
    /// and named. Elsewhere the whole around it is lost.
    fn lose(&mut self, name: &str, sure: bool) -> Option<()> {
        self.losses += 1;
        sure.then(|| {
            self.found.lost.insert(name.to_owned(), Limit::Package);
        })
    }
    /// The same. Where it is `certain` that it speaks of members in two parts, no description
    /// in OpenAPI can say it.
    fn across(&mut self, name: &str, sure: bool, certain: bool) -> Option<()> {
        if !certain {
            return self.lose(name, sure);
        }
        self.losses += 1;
        sure.then(|| {
            let lost = self.found.lost.entry(name.to_owned());
            lost.or_insert(Limit::OpenApi);
        })
    }
    /// More that a member with its own place must meet.
    fn more(&mut self, member: &str, value: Value) {
        if self.told.insert((member.to_owned(), value.to_string())) {
            let all = self.found.members.entry(member.to_owned());
            all.or_default().push(value);
        }
    }
    /// One schema further in.
    fn deeper<T>(&mut self, go: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth == DEPTH {
            return None;
        }
        self.depth += 1;
        let found = go(self);
        self.depth -= 1;
        found
    }

    /// The schema as the body alone has to meet it. `sure` where every input has to meet it.
    /// Nothing where the body alone cannot tell.
    fn part(&mut self, at: &str, sure: bool) -> Option<Part> {
        let around = self.watched;
        let own = |it: JsonRef<'_>| {
            it.get("unevaluatedProperties")
                .is_some_and(|it| !trivial(it))
        };
        self.watched |= self.at(at).is_some_and(own);
        let part = self.deeper(|work| work.whole(at, sure));
        self.watched = around;
        part
    }
    fn whole(&mut self, at: &str, sure: bool) -> Option<Part> {
        self.left = self.left.checked_sub(1)?;
        let schema = self.at(at)?;
        if let Some(value) = schema.as_bool() {
            let value = value.into();
            return Some(Part { same: true, value });
        }
        // Its references mean something else outside of it.
        if schema.get("$id").is_some() {
            return None;
        }
        let (mut draft, before) = (Draft::default(), self.losses);
        for name in keywords(schema).filter(|name| name != "unevaluatedProperties") {
            if self.keyword(at, schema, &name, sure, &mut draft).is_none() {
                self.lose(&name, sure)?;
                draft.changed = true;
            }
        }
        let name = "unevaluatedProperties";
        let rule = schema.get(name).filter(|_| self.watched);
        if rule.is_some_and(trivial) {
            // It allows all, and tells the schema around it that every member was looked at.
            draft.out.insert(name.into(), true.into());
        } else if let Some(rule) = rule {
            // It counts what the keywords beside it look at, so they must all be there.
            let seen = |name: &String| schema.get("properties").and_then(|it| it.get(name));
            if self.losses == before && self.placed.members.keys().all(|it| seen(it).is_some()) {
                let rule = match rule.as_bool() {
                    Some(value) => value.into(),
                    None => self.copy(&format!("{at}/{name}")),
                };
                draft.out.insert(name.into(), rule);
            } else {
                self.lose(name, sure)?;
                draft.changed = true;
            }
        }
        if !draft.more.is_empty() {
            let all = draft.out.entry("allOf").or_insert(json!([]));
            if let Value::Array(all) = all {
                all.append(&mut draft.more);
            }
        }
        Some(Part {
            same: !draft.changed,
            value: draft.out.into(),
        })
    }

    /// A part inside another, for the body.
    fn inner(&mut self, at: &str, sure: bool, draft: &mut Draft) -> Option<Value> {
        let part = self.part(at, sure)?;
        draft.changed |= !part.same;
        Some(match part.same {
            true => self.copy(at),
            false => part.value,
        })
    }

    fn keyword(
        &mut self,
        at: &str,
        schema: JsonRef<'a>,
        name: &str,
        sure: bool,
        draft: &mut Draft,
    ) -> Option<()> {
        let here = format!("{at}/{}", token(name));
        let rule = schema.get(name)?;
        let whole: &'a Placed = self.placed;
        let (top, rest, placed) = (at == whole.input, whole.rest, &whole.members);
        match name {
            "properties" => {
                let mut kept = Map::new();
                for (key, value) in members(rule) {
                    let here = format!("{here}/{}", token(&key));
                    match placed.contains_key(&key) {
                        // Its own schema stands at its place.
                        true if top || trivial(value) => {}
                        true if sure => {
                            let value = self.copy(&here);
                            self.more(&key, value);
                            draft.changed = true;
                        }
                        true => return None,
                        false if rest => {
                            let value = self.copy(&here);
                            kept.insert(key, value);
                        }
                        false => {}
                    }
                }
                if !kept.is_empty() {
                    draft.out.insert(name.into(), kept.into());
                }
            }
            "patternProperties" => {
                let (mut kept, mut lost) = (Map::new(), false);
                for (pattern, value) in members(rule) {
                    let here = format!("{here}/{}", token(&pattern));
                    for key in placed.keys().filter(|_| !trivial(value)) {
                        match fits(&pattern, key) {
                            Some(false) => {}
                            Some(true) if sure => {
                                let value = self.copy(&here);
                                self.more(key, value);
                            }
                            _ => lost = true,
                        }
                    }
                    if rest {
                        kept.insert(pattern, self.copy(&here));
                    }
                }
                if lost {
                    self.lose(name, sure)?;
                }
                if !kept.is_empty() {
                    draft.out.insert(name.into(), kept.into());
                }
            }
            "additionalProperties" => {
                let mut lost = false;
                for key in placed.keys().filter(|_| !trivial(rule)) {
                    match own(schema, key) {
                        Some(true) => {}
                        Some(false) if sure => {
                            let value = self.copy(&here);
                            self.more(key, value);
                        }
                        _ => lost = true,
                    }
                }
                if lost {
                    self.lose(name, sure)?;
                }
                if rest {
                    draft.out.insert(name.into(), self.copy(&here));
                }
            }
            "propertyNames" => {
                let mut lost = false;
                for key in placed.keys() {
                    match admits(rule, key) {
                        Some(true) => {}
                        // It never comes.
                        Some(false) if sure => self.more(key, false.into()),
                        _ => lost = true,
                    }
                }
                if lost {
                    self.lose(name, sure)?;
                }
                if rest {
                    draft.out.insert(name.into(), self.copy(&here));
                }
            }
            "required" => {
                let mut kept = vec![];
                for key in texts(rule) {
                    match self.has(&key, false) {
                        Has::Always => draft.changed = true,
                        Has::Maybe if !placed.contains_key(&key) => kept.push(key),
                        _ => {
                            self.lose(name, sure)?;
                            draft.changed = true;
                        }
                    }
                }
                if !kept.is_empty() {
                    draft.out.insert(name.into(), kept.into());
                }
            }
            "minProperties" | "maxProperties" => {
                if self.holds(at, schema, name, false) == Some(true) {
                    draft.changed = true;
                    return Some(());
                }
                let number = rule.as_number()?.to_u64()?;
                let varies = placed.values().any(|always| !always);
                // That every member comes, or none but those that always do, is no matter of
                // several parts.
                let most = match rest {
                    true => whole.most,
                    false => Some(placed.len() as u64),
                };
                let several = match name {
                    "minProperties" => most.is_none_or(|most| number < most),
                    _ => number > self.always(),
                };
                let vary = placed.iter().filter(|(_, always)| !**always);
                let one = !rest && whole.one_object(vary.map(|(name, _)| name));
                let certain = several && !one;
                if !rest || (varies && !sure) {
                    draft.changed = true;
                    return self.across(name, sure, certain);
                }
                let left = match name {
                    "minProperties" => number.saturating_sub(placed.len() as u64),
                    _ => number.checked_sub(self.always())?,
                };
                if left > 0 || name == "maxProperties" {
                    draft.out.insert(name.into(), left.into());
                }
                draft.changed |= !placed.is_empty();
                if varies {
                    self.across(name, sure, certain)?;
                }
            }
            "dependentRequired" => {
                let mut kept = Map::new();
                for (key, value) in members(rule) {
                    let all = texts(value).filter(|name| *name != key);
                    let left: Vec<_> = all
                        .filter(|name| self.has(name, false) != Has::Always)
                        .collect();
                    let has = self.has(&key, false);
                    if left.is_empty() || has == Has::Never {
                        draft.changed = true;
                        continue;
                    }
                    let across = left.iter().any(|name| !rest || placed.contains_key(name));
                    if across || (has == Has::Maybe && placed.contains_key(&key)) {
                        let come = |name: &String| self.has(name, false) != Has::Never;
                        let one = whole.one_object(left.iter().chain([&key]));
                        let certain = has == Has::Maybe && left.iter().all(come) && !one;
                        self.across(name, sure, certain)?;
                        draft.changed = true;
                    } else if has == Has::Always {
                        draft.more.push(json!({"required": left}));
                        draft.changed = true;
                    } else {
                        draft.changed |= texts(value).count() != left.len();
                        kept.insert(key, left.into());
                    }
                }
                if !kept.is_empty() {
                    draft.out.insert(name.into(), kept.into());
                }
            }
            "dependentSchemas" => {
                let mut kept = Map::new();
                for (key, value) in members(rule) {
                    let here = format!("{here}/{}", token(&key));
                    let has = self.has(&key, false);
                    if has == Has::Never || trivial(value) {
                        continue;
                    }
                    let mine = placed.contains_key(&key);
                    let part = match has {
                        Has::Maybe if mine => None,
                        _ => self.inner(&here, sure && has == Has::Always, draft),
                    };
                    match part {
                        None => {
                            self.lose(name, sure)?;
                            draft.changed = true;
                        }
                        Some(part) if mine => {
                            draft.changed = true;
                            draft.more.extend(Some(part).filter(says));
                        }
                        Some(part) => {
                            kept.insert(key, part);
                        }
                    }
                }
                if !kept.is_empty() {
                    draft.out.insert(name.into(), kept.into());
                }
            }
            "allOf" => {
                let mut kept = vec![];
                for index in 0..rule.len()? {
                    match self.inner(&format!("{here}/{index}"), sure, draft) {
                        Some(part) => kept.extend(Some(part).filter(says)),
                        None => {
                            self.lose(name, sure)?;
                            draft.changed = true;
                        }
                    }
                }
                if !kept.is_empty() {
                    draft.out.insert(name.into(), kept.into());
                }
            }
            "anyOf" | "oneOf" | "not" | "if" => {
                if !self.watched && self.holds(at, schema, name, false) == Some(true) {
                    draft.changed = true;
                    return Some(());
                }
                if !rest {
                    return None;
                }
                if name == "if" {
                    let mut kept = Map::new();
                    for name in ["if", "then", "else"] {
                        if schema.get(name).is_some() {
                            let part = self.inner(&format!("{at}/{name}"), false, draft)?;
                            kept.insert(name.into(), part);
                        }
                    }
                    draft.out.append(&mut kept);
                    return Some(());
                }
                let part = match rule.len().filter(|_| name != "not") {
                    None => self.inner(&here, false, draft)?,
                    Some(count) => (0..count)
                        .map(|index| self.inner(&format!("{here}/{index}"), false, draft))
                        .collect::<Option<Vec<_>>>()?
                        .into(),
                };
                draft.out.insert(name.into(), part);
            }
            // Said with `if`, or without it nothing.
            "then" | "else" => {}
            "$ref" => {
                let target = self.target(rule)?;
                self.open.push(target.clone());
                let part = self.part(&target, sure);
                self.open.pop();
                let part = part?;
                match part.same {
                    true => {
                        draft.out.insert(name.into(), self.copy(&here));
                    }
                    false => {
                        draft.changed = true;
                        draft.more.extend(Some(part.value).filter(says));
                    }
                }
            }
            "$dynamicRef" | "const" | "enum" => return None,
            _ if NOTHING.contains(&name) => {}
            "type" => {
                draft.out.insert(name.into(), self.copy(&here));
            }
            _ if top => {
                self.found.said.insert(name.into());
            }
            _ => {
                draft.out.insert(name.into(), self.copy(&here));
            }
        }
        Some(())
    }

    /// The schema of this document that a reference names, unless it is already open.
    fn target(&self, rule: JsonRef<'_>) -> Option<String> {
        target(rule).filter(|target| !self.open.contains(target))
    }

    /// Whether every input meets a schema, or none does, by its members' names alone. With
    /// `no_body` it is about requests without a body.
    fn truth(&mut self, at: &str, no_body: bool) -> Option<bool> {
        self.deeper(|work| work.judged(at, no_body))
    }
    fn judged(&mut self, at: &str, no_body: bool) -> Option<bool> {
        self.left = self.left.checked_sub(1)?;
        let schema = self.at(at)?;
        if let Some(value) = schema.as_bool() {
            return Some(value);
        }
        if schema.get("$id").is_some() {
            return None;
        }
        let names: Vec<_> = keywords(schema).collect();
        all(names
            .iter()
            .map(|name| self.holds(at, schema, name, no_body)))
    }

    fn holds(&mut self, at: &str, schema: JsonRef<'a>, name: &str, no_body: bool) -> Option<bool> {
        let here = format!("{at}/{}", token(name));
        let rule = schema.get(name)?;
        let whole: &'a Placed = self.placed;
        let (placed, known) = (&whole.members, !whole.rest || no_body);
        match name {
            "type" => Some(match rule.as_str() {
                Some(one) => one == "object",
                None => texts(rule).any(|one| one == "object"),
            }),
            "required" => all(texts(rule).map(|key| match self.has(&key, no_body) {
                Has::Always => Some(true),
                Has::Maybe => None,
                Has::Never => Some(false),
            })),
            "minProperties" | "maxProperties" => {
                let number = rule.as_number()?.to_u64()?;
                let least = match no_body {
                    true => self.always(),
                    false => self.always().max(self.placed.least),
                };
                let most = match known {
                    true => Some(placed.len() as u64),
                    false => self.placed.most,
                };
                let (met, missed) = match name {
                    "minProperties" => (least >= number, most.is_some_and(|most| most < number)),
                    _ => (most.is_some_and(|most| most <= number), least > number),
                };
                (met != missed).then_some(met)
            }
            "properties" => all(members(rule).map(|(key, value)| {
                let meets = trivial(value) || self.has(&key, no_body) == Has::Never;
                meets.then_some(true)
            })),
            "patternProperties" => (trivial_values(rule)
                || (known
                    && members(rule)
                        .all(|(it, _)| placed.keys().all(|key| fits(&it, key) == Some(false)))))
            .then_some(true),
            "additionalProperties" | "unevaluatedProperties" => (trivial(rule)
                || (known && placed.keys().all(|key| own(schema, key) == Some(true))))
            .then_some(true),
            "propertyNames" => {
                (known && placed.keys().all(|key| admits(rule, key) == Some(true))).then_some(true)
            }
            "dependentRequired" => all(members(rule).map(|(key, value)| {
                let needs = all(texts(value).map(|key| match self.has(&key, no_body) {
                    Has::Always => Some(true),
                    Has::Maybe => None,
                    Has::Never => Some(false),
                }));
                match self.has(&key, no_body) {
                    Has::Always => needs,
                    Has::Maybe => needs.filter(|it| *it),
                    Has::Never => Some(true),
                }
            })),
            "dependentSchemas" => {
                let each = members(rule).map(|(key, _)| match self.has(&key, no_body) {
                    Has::Never => Some(true),
                    has => {
                        let it = self.truth(&format!("{here}/{}", token(&key)), no_body);
                        it.filter(|it| *it || has == Has::Always)
                    }
                });
                all(each)
            }
            "allOf" => all((0..rule.len()?).map(|n| self.truth(&format!("{here}/{n}"), no_body))),
            "anyOf" => {
                let each = (0..rule.len()?)
                    .map(|n| self.truth(&format!("{here}/{n}"), no_body).map(|it| !it));
                all(each).map(|none| !none)
            }
            "oneOf" => {
                let each: Vec<_> = (0..rule.len()?)
                    .map(|n| self.truth(&format!("{here}/{n}"), no_body))
                    .collect();
                let met = each.iter().filter(|it| **it == Some(true)).count();
                match each.contains(&None) {
                    _ if met > 1 => Some(false),
                    true => None,
                    false => Some(met == 1),
                }
            }
            "not" => self.truth(&here, no_body).map(|it| !it),
            "if" => {
                let mut branch = |name: &str| match schema.get(name) {
                    Some(_) => self.truth(&format!("{at}/{name}"), no_body),
                    None => Some(true),
                };
                let (then, other) = (branch("then"), branch("else"));
                match self.truth(&here, no_body) {
                    Some(true) => then,
                    Some(false) => other,
                    None => then.filter(|_| then == other),
                }
            }
            "$ref" => {
                let target = self.target(rule)?;
                self.open.push(target.clone());
                let truth = self.truth(&target, no_body);
                self.open.pop();
                truth
            }
            "$dynamicRef" | "const" | "enum" => None,
            _ => Some(true),
        }
    }
}

/// Whether all hold, as far as it is known.
fn all(each: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut met = Some(true);
    for one in each {
        match one {
            Some(false) => return Some(false),
            None => met = None,
            Some(true) => {}
        }
    }
    met
}

fn members<'a>(of: JsonRef<'a>) -> impl Iterator<Item = (String, JsonRef<'a>)> {
    let all = of.members().into_iter().flatten();
    all.filter_map(|member| Some((member.name.as_str()?.into_owned(), member.value)))
}
fn texts<'a>(of: JsonRef<'a>) -> impl Iterator<Item = String> {
    let all = of.elements().into_iter().flatten();
    all.filter_map(|it| Some(it.as_str()?.into_owned()))
}
/// The place in this document that a reference names plainly.
fn target(rule: JsonRef<'_>) -> Option<String> {
    let text = rule.as_str()?;
    let target = text.strip_prefix('#')?;
    (target.starts_with('/') && !target.contains('%')).then(|| target.to_owned())
}
/// A schema that asks for nothing.
fn trivial(schema: JsonRef<'_>) -> bool {
    schema.as_bool() == Some(true)
        || (schema.members().is_some() && schema.is_empty() == Some(true))
}
fn trivial_values(of: JsonRef<'_>) -> bool {
    members(of).all(|(_, value)| trivial(value))
}
fn says(schema: &Value) -> bool {
    *schema != Value::Bool(true) && *schema != json!({})
}

/// Whether `properties` or `patternProperties` of a schema speak of a member, so that
/// `additionalProperties` does not.
fn own(schema: JsonRef<'_>, key: &str) -> Option<bool> {
    let named = |it: JsonRef<'_>| it.get(key).is_some();
    if schema.get("properties").is_some_and(named) {
        return Some(true);
    }
    let patterns = schema.get("patternProperties");
    let each = patterns.into_iter().flat_map(members);
    all(each.map(|(pattern, _)| fits(&pattern, key).map(|it| !it))).map(|none| !none)
}

/// Whether a name fits a regular expression. Only fixed text with or without its two
/// anchors is read here.
fn fits(pattern: &str, name: &str) -> Option<bool> {
    let start = pattern.strip_prefix('^');
    let text = start.unwrap_or(pattern);
    let end = text.strip_suffix('$');
    let text = end.unwrap_or(text);
    let fixed = |byte: u8| byte.is_ascii_alphanumeric() || b"_- ".contains(&byte);
    text.bytes().all(fixed).then(|| match (start, end) {
        (Some(_), Some(_)) => name == text,
        (Some(_), None) => name.starts_with(text),
        (None, Some(_)) => name.ends_with(text),
        (None, None) => name.contains(text),
    })
}

/// Whether `propertyNames` lets a name be there.
fn admits(rule: JsonRef<'_>, name: &str) -> Option<bool> {
    if let Some(value) = rule.as_bool() {
        return Some(value);
    }
    let length = name.chars().count() as u64;
    let number = |it: JsonRef<'_>| it.as_number().and_then(|it| it.to_u64());
    let same = |it: JsonRef<'_>| it.as_str().is_some_and(|text| text == name);
    all(members(rule).map(|(keyword, value)| match &*keyword {
        "type" => Some(match value.as_str() {
            Some(one) => one == "string",
            None => texts(value).any(|one| one == "string"),
        }),
        "minLength" => number(value).map(|least| length >= least),
        "maxLength" => number(value).map(|most| length <= most),
        "pattern" => fits(&value.as_str()?, name),
        "const" => Some(same(value)),
        "enum" => Some(value.elements()?.any(same)),
        "title" | "description" | "examples" | "$comment" => Some(true),
        _ => None,
    }))
}

/// Every member that an object has to have, also by `allOf`.
pub(crate) fn required(document: &ConformantDocument, at: &str) -> BTreeSet<String> {
    let (mut found, mut seen) = (BTreeSet::new(), BTreeSet::new());
    let mut ahead = vec![at.to_owned()];
    while let Some(at) = ahead.pop() {
        let Some(schema) = document.value().at(&at).filter(|_| seen.insert(at.clone())) else {
            continue;
        };
        // In a schema with an $id a reference is not one into this document.
        if schema.get("$id").is_some() {
            continue;
        }
        found.extend(schema.get("required").into_iter().flat_map(texts));
        let count = schema.get("allOf").and_then(|it| it.len()).unwrap_or(0);
        ahead.extend((0..count).rev().map(|n| format!("{at}/allOf/{n}")));
        ahead.extend(schema.get("$ref").and_then(target));
    }
    found
}

/// Whether a keyword could speak of a member that the object's `properties` do not name.
pub(crate) fn unseen(
    document: &ConformantDocument,
    at: &str,
    keyword: &str,
    known: &dyn Fn(&str) -> bool,
) -> bool {
    let mut seen = BTreeSet::new();
    let mut ahead = vec![(at.to_owned(), Some(keyword.to_owned()))];
    while let Some((at, only)) = ahead.pop() {
        if !seen.insert((at.clone(), only.clone())) {
            continue;
        }
        let Some(schema) = document.value().at(&at) else {
            return true;
        };
        if schema.get("$id").is_some() {
            return true;
        }
        let names = match only {
            Some(name) => vec![name],
            None => keywords(schema).collect(),
        };
        for name in names {
            let Some(rule) = schema.get(&name) else {
                continue;
            };
            let here = format!("{at}/{name}");
            let strange = |key: String| !known(&key);
            match &*name {
                "properties" if members(rule).any(|(key, _)| strange(key)) => return true,
                "required" if texts(rule).any(strange) => return true,
                "dependentRequired" => {
                    let mut each = members(rule);
                    if each.any(|(key, value)| strange(key) || texts(value).any(strange)) {
                        return true;
                    }
                }
                "dependentSchemas" => {
                    for (key, _) in members(rule) {
                        ahead.push((format!("{here}/{}", token(&key)), None));
                        if strange(key) {
                            return true;
                        }
                    }
                }
                "allOf" | "anyOf" | "oneOf" => {
                    let count = rule.len().unwrap_or(0);
                    ahead.extend((0..count).map(|n| (format!("{here}/{n}"), None)));
                }
                "not" | "if" | "then" | "else" => ahead.push((here, None)),
                "enum" => {
                    let mut each = rule.elements().into_iter().flatten().flat_map(members);
                    if each.any(|(key, _)| strange(key)) {
                        return true;
                    }
                }
                "const" if members(rule).any(|(key, _)| strange(key)) => return true,
                "$ref" => match target(rule) {
                    Some(target) => ahead.push((target, None)),
                    None => return true,
                },
                "$dynamicRef" => return true,
                _ => {}
            }
        }
    }
    false
}
