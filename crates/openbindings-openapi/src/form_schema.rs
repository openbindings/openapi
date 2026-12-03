//! The three schema positions a form reads: its object, each named property, and its
//! items. Resolve references in the client's immutable resource graph, before extracting
//! wire facts. The original schemas remain available for pull and for the client's writer.
use crate::{Error, ErrorKind, analysis, check, form::referenced, projection::J};
use dynamic_openapi_client::{
    Cancellation, Diagnostic, Document, Limits,
    exact::{Value, ValueKind},
    schema::{SchemaDescription, SchemaHandle, SchemaProfile},
};
use openbindings::WorkControl;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Reader<'a> {
    pub document: &'a Document,
    pub limits: &'a Limits,
    pub control: &'a dyn WorkControl,
    pub cancellation: &'a Cancellation,
    pub openapi30: bool,
}

enum Issue {
    Unreadable,
    Dialect,
    Stopped(Error),
}
impl From<Diagnostic> for Issue {
    fn from(d: Diagnostic) -> Self {
        analysis::stopped(&d, "description-limit").map_or(Self::Unreadable, Self::Stopped)
    }
}
impl From<Error> for Issue {
    fn from(e: Error) -> Self {
        Self::Stopped(e)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Position {
    Body,
    Property,
    Items,
}

/// The finite schema facts shared by pull and invocation.
pub(crate) enum Schema {
    Absent,
    Readable {
        wire: Value,
        /// Authored contributors when the root was resolved. Pull uses their full
        /// assertions when it projects Base64 fields specific to this media type.
        roots: Vec<Value>,
        conflicts: BTreeMap<String, Conflict>,
        composed_30: bool,
    },
    Unreadable,
    /// A 3.1 property belongs to a dialect outside OA31-079.
    Dialect,
}

#[derive(Default)]
pub(crate) struct Conflict {
    pub property: bool,
    pub items: bool,
}

const DIALECTS: [&str; 3] = [
    "https://spec.openapis.org/oas/3.1/dialect/base",
    "https://spec.openapis.org/oas/3.1/dialect/2024-11-10",
    "https://json-schema.org/draft/2020-12/schema",
];

fn declares_property(schema: &Value) -> bool {
    schema
        .get("properties")
        .is_some_and(|p| p.members().is_some_and(|mut m| m.next().is_some()))
}

fn other_dialect(schema: &Value) -> bool {
    schema.get("$id").is_some()
        && schema
            .get("$schema")
            .is_some_and(|d| !d.as_str().is_some_and(|d| DIALECTS.contains(&d)))
}

impl Reader<'_> {
    pub fn read(
        &self,
        schema: Option<&SchemaDescription>,
        form: bool,
        budget: &mut usize,
    ) -> Result<Schema, Error> {
        let Some(schema) = schema else {
            return Ok(Schema::Absent);
        };
        let read = (|| {
            self.profile(&schema.profile, &schema.value, Position::Body, form)?;
            if !form || !self.needs_resolution(&schema.value)? {
                return Ok(Schema::Readable {
                    wire: schema.value.clone(),
                    roots: Vec::new(),
                    conflicts: BTreeMap::new(),
                    composed_30: false,
                });
            }
            self.resolve(&schema.value, budget)
        })();
        match read {
            Ok(schema) => Ok(schema),
            Err(Issue::Dialect) => Ok(Schema::Dialect),
            Err(Issue::Unreadable) => Ok(Schema::Unreadable),
            Err(Issue::Stopped(error)) => Err(error),
        }
    }

    fn profile(
        &self,
        profile: &SchemaProfile,
        value: &Value,
        position: Position,
        form: bool,
    ) -> Result<(), Issue> {
        match profile {
            SchemaProfile::OpenApi30 if self.openapi30 => Ok(()),
            SchemaProfile::JsonSchema { dialect_uri } if !self.openapi30 => {
                if DIALECTS.contains(&dialect_uri.as_str()) {
                    Ok(())
                } else if form && (position != Position::Body || declares_property(value)) {
                    Err(Issue::Dialect)
                } else {
                    Err(Issue::Unreadable)
                }
            }
            _ => Err(Issue::Unreadable),
        }
    }

    /// Preserve the indexed wire schema without copying in the common inline case.
    fn needs_resolution(&self, root: &Value) -> Result<bool, Issue> {
        if referenced(root, self.openapi30) {
            return Ok(true);
        }
        let mut resolve = false;
        let properties = root.get("properties");
        for (_, property) in properties
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten()
        {
            check(self.control)?;
            let items = property.get("items");
            if !self.openapi30
                && (other_dialect(&property) || items.as_ref().is_some_and(other_dialect))
            {
                return Err(Issue::Dialect);
            }
            let resolve_facts = |schema: &Value| {
                referenced(schema, self.openapi30)
                    || (self.openapi30 && schema.get("allOf").is_some())
            };
            resolve |= resolve_facts(&property) || items.as_ref().is_some_and(resolve_facts);
        }
        Ok(resolve)
    }

    fn handle(&self, value: &Value) -> Result<SchemaHandle, Issue> {
        let id = value.source_context().id;
        self.document
            .resources()
            .find(|r| r.root().source_context().id == id)
            .ok_or(Issue::Unreadable)?
            .schema_at(&value.location().pointer)
            .map_err(Issue::from)
    }

    /// A 3.0 Reference Object contributes only its target. In 3.1 all the schema
    /// objects along the chain contribute, with each edge interpreted at its own site.
    fn chain(
        &self,
        value: &Value,
        position: Position,
        work: &mut usize,
    ) -> Result<Vec<Value>, Issue> {
        let mut value = value.clone();
        let mut seen = BTreeSet::new();
        let mut parts = Vec::new();
        loop {
            check(self.control)?;
            *work = work
                .checked_sub(1)
                .ok_or_else(|| Error::new(ErrorKind::Limit, "description-limit"))?;
            if !self.openapi30 {
                if value.get("$dynamicRef").is_some() {
                    return Err(Issue::Unreadable);
                }
                if ["$id", "$schema", "$anchor", "$dynamicAnchor"]
                    .iter()
                    .any(|key| value.get(key).is_some())
                {
                    let handle = self.handle(&value)?;
                    self.profile(handle.profile(), &value, position, true)?;
                }
            }
            if value.get("$ref").is_none() {
                parts.push(value);
                return Ok(parts);
            }
            let id = value.source_context().id;
            let location = value.location();
            if !seen.insert((id, location.start)) {
                return Err(Issue::Unreadable);
            }
            if seen.len()
                > self
                    .limits
                    .reference_steps
                    .min(self.limits.schema_fact_depth)
            {
                return Err(Issue::Stopped(Error::new(
                    ErrorKind::Limit,
                    "description-limit",
                )));
            }
            let handle = self.handle(&value)?;
            let edge = handle.references()?.next().ok_or(Issue::Unreadable)?;
            let resolved = edge.resolve_static_with_cancellation(self.cancellation)?;
            let target = resolved.target();
            self.profile(target.profile(), &target.authored(), position, true)?;
            if !self.openapi30 && value.members().is_some_and(|m| m.len() > 1) {
                parts.push(value);
            }
            value = target.authored();
        }
    }

    fn resolve(&self, root: &Value, budget: &mut usize) -> Result<Schema, Issue> {
        let mut work = self.limits.schema_fact_work;
        let roots = self.chain(root, Position::Body, &mut work)?;
        if let [only] = roots.as_slice()
            && !self.needs_resolution(only)?
        {
            return Ok(Schema::Readable {
                wire: only.clone(),
                roots,
                conflicts: BTreeMap::new(),
                composed_30: false,
            });
        }
        let mut remaining = *budget;
        let mut view = View {
            reader: self,
            budget: &mut remaining,
            work,
            conflicts: BTreeMap::new(),
            composed_30: false,
        };
        let text = view
            .object(&roots, Position::Body, &mut Conflict::default())?
            .text();
        let wire = Value::parse_with_cancellation(text, self.limits.clone(), self.cancellation)?;
        let View {
            conflicts,
            composed_30,
            ..
        } = view;
        *budget = remaining;
        Ok(Schema::Readable {
            wire,
            roots,
            conflicts,
            composed_30,
        })
    }
}

// Only keywords the form writer or its client admission reads are copied. This avoids
// expanding references into schema constraints, nested JSON properties, or payloads.
const KEYWORDS: &[&str] = &[
    "type",
    "format",
    "nullable",
    "contentEncoding",
    "properties",
    "items",
    "additionalProperties",
    "prefixItems",
    "patternProperties",
    "unevaluatedProperties",
    "allOf",
    "anyOf",
    "oneOf",
    "not",
    "if",
    "then",
    "else",
];

struct View<'a, 'd> {
    reader: &'a Reader<'d>,
    budget: &'a mut usize,
    work: usize,
    conflicts: BTreeMap<String, Conflict>,
    composed_30: bool,
}
impl View<'_, '_> {
    fn charge(&mut self, bytes: usize) -> Result<(), Issue> {
        *self.budget = self
            .budget
            .checked_sub(bytes)
            .ok_or_else(|| Error::new(ErrorKind::Limit, "result-limit"))?;
        Ok(())
    }

    /// Write a bounded view for a schema intersection. Values and property names retain
    /// their original spelling/identity until each child reference has been resolved.
    fn object(
        &mut self,
        parts: &[Value],
        position: Position,
        conflict: &mut Conflict,
    ) -> Result<J, Issue> {
        let compose = self.reader.openapi30 && position != Position::Body;
        let mut disagree_on_type = false;
        let mut format_rows = [false; 2];
        let mut facts = BTreeMap::<&str, Value>::new();
        let mut properties = BTreeMap::<String, Vec<Value>>::new();
        let mut items = Vec::new();
        for part in parts {
            check(self.reader.control)?;
            match part.kind() {
                ValueKind::Boolean if !self.reader.openapi30 => {
                    if part.as_bool() == Some(false) {
                        return if parts.len() == 1 {
                            Ok(J::Bool(false))
                        } else {
                            Err(Issue::Unreadable)
                        };
                    }
                    continue;
                }
                ValueKind::Object => {}
                _ => return Err(Issue::Unreadable),
            }
            for &key in KEYWORDS {
                let Some(v) = part.get(key) else { continue };
                match key {
                    "allOf" if compose => {}
                    "type" if compose && v.as_str().is_some() => {
                        let previous = facts.get(key).and_then(Value::as_str);
                        match (previous, v.as_str()) {
                            (None, _) | (Some("number"), Some("integer")) => {
                                facts.insert(key, v);
                            }
                            (Some("integer"), Some("number")) => {}
                            (left, right) => disagree_on_type |= left != right,
                        }
                    }
                    "format" if compose && v.as_str().is_some() => {
                        let format = v.as_str().unwrap_or_default();
                        let binary = matches!(format, "binary" | "byte");
                        format_rows[usize::from(binary)] = true;
                        let previous = facts.get(key).and_then(Value::as_str);
                        // OA30-019 and OA30-020 read byte even if another format is present.
                        if previous.is_none()
                            || format == "byte"
                            || (binary && !matches!(previous, Some("byte" | "binary")))
                        {
                            facts.insert(key, v);
                        }
                    }
                    "properties" if position == Position::Body => {
                        for (name, property) in v.members().ok_or(Issue::Unreadable)? {
                            check(self.reader.control)?;
                            // JSON escaping can expand one control byte to six bytes.
                            self.charge(name.len().saturating_mul(6).saturating_add(64))?;
                            properties
                                .entry(name.to_owned())
                                .or_default()
                                .push(property);
                        }
                    }
                    "items" if position == Position::Property => items.push(v),
                    "properties" | "items" => {}
                    "format" if !self.reader.openapi30 => {
                        if v.as_str() == Some("binary") {
                            facts.insert(key, v);
                        }
                    }
                    "nullable" if !self.reader.openapi30 => {}
                    "contentEncoding" if self.reader.openapi30 => {}
                    "additionalProperties" | "patternProperties" | "unevaluatedProperties"
                        if position != Position::Body => {}
                    _ => {
                        if let Some(previous) = facts.insert(key, v.clone())
                            && previous.raw() != v.raw()
                            && !(previous.as_str().is_some() && previous.as_str() == v.as_str())
                        {
                            // Agreeing nullable forms give the same wire type (OA31-079).
                            if key != "type" || !same_type(&previous, &v) {
                                return Err(Issue::Unreadable);
                            }
                        }
                    }
                }
            }
        }
        let no_default = disagree_on_type
            || (format_rows == [true, true]
                && facts.get("type").and_then(Value::as_str) == Some("string"));
        match position {
            Position::Body => {}
            Position::Property => conflict.property = no_default,
            Position::Items => conflict.items = no_default,
        }
        let mut members = Vec::new();
        for (key, value) in facts {
            self.charge(
                key.len()
                    .saturating_add(value.raw().len())
                    .saturating_add(64),
            )?;
            members.push((key.into(), J::Raw(value.raw().to_owned())));
        }
        if !properties.is_empty() {
            let mut fields = Vec::with_capacity(properties.len());
            for (name, roots) in properties {
                let mut conflict = Conflict::default();
                let property = self.child(&roots, Position::Property, &mut conflict)?;
                if conflict.property || conflict.items {
                    self.conflicts.insert(name.clone(), conflict);
                }
                fields.push((name, property));
            }
            members.push(("properties".into(), J::Obj(fields)));
        }
        if !items.is_empty() {
            members.push((
                "items".into(),
                self.child(&items, Position::Items, conflict)?,
            ));
        }
        self.charge(64)?;
        Ok(J::Obj(members))
    }

    fn child(
        &mut self,
        roots: &[Value],
        position: Position,
        conflict: &mut Conflict,
    ) -> Result<J, Issue> {
        let mut parts = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending: Vec<_> = roots
            .iter()
            .cloned()
            .rev()
            .map(|value| (value, 0))
            .collect();
        while let Some((root, depth)) = pending.pop() {
            match self.reader.chain(&root, position, &mut self.work) {
                Ok(chain) => {
                    for part in chain {
                        if self.reader.openapi30 {
                            if !seen.insert((part.source_context().id, part.location().start)) {
                                continue;
                            }
                            if let Some(all_of) = part.get("allOf") {
                                self.composed_30 = true;
                                let children = all_of.elements().ok_or(Issue::Unreadable)?;
                                if depth >= self.reader.limits.schema_fact_depth
                                    || children.len() > self.work.saturating_sub(pending.len())
                                {
                                    return Err(
                                        Error::new(ErrorKind::Limit, "description-limit").into()
                                    );
                                }
                                let start = pending.len();
                                pending.extend(children.map(|child| (child, depth + 1)));
                                pending[start..].reverse();
                            }
                        }
                        parts.push(part);
                    }
                }
                // In 3.0 an unresolved member affects that member alone. Keep its
                // reference so the writer can refuse it if a value actually uses it.
                Err(Issue::Unreadable) if self.reader.openapi30 && root.get("$ref").is_some() => {
                    self.charge(root.raw().len())?;
                    return Ok(J::Raw(root.raw().to_owned()));
                }
                Err(issue) => return Err(issue),
            }
        }
        self.object(&parts, position, conflict)
    }
}

/// OA31-079 reads a single type name, optionally alongside null.
fn same_type(a: &Value, b: &Value) -> bool {
    fn name(value: &Value) -> Option<Value> {
        if value.as_str().is_some() {
            return Some(value.clone());
        }
        let mut types = value.elements()?;
        let first = types.next()?;
        match types.len() {
            0 => Some(first),
            1 => {
                let second = types.next()?;
                match (first.as_str()?, second.as_str()?) {
                    ("null", _) => Some(second),
                    (_, "null") => Some(first),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    name(a)
        .zip(name(b))
        .is_some_and(|(a, b)| a.as_str().is_some() && a.as_str() == b.as_str())
}
