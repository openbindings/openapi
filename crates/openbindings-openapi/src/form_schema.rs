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
    },
    Unreadable,
    /// A 3.1 property belongs to a dialect outside OA31-079.
    Dialect,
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
            resolve |= referenced(&property, self.openapi30)
                || items
                    .as_ref()
                    .is_some_and(|v| referenced(v, self.openapi30));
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
            });
        }
        let mut remaining = *budget;
        let mut view = View {
            reader: self,
            budget: &mut remaining,
            work,
        };
        let text = view.object(&roots, Position::Body)?.text();
        let wire = Value::parse_with_cancellation(text, self.limits.clone(), self.cancellation)?;
        *budget = remaining;
        Ok(Schema::Readable { wire, roots })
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
    fn object(&mut self, parts: &[Value], position: Position) -> Result<J, Issue> {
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
                    "format" | "nullable" if !self.reader.openapi30 => {}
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
                fields.push((name, self.child(&roots, Position::Property)?));
            }
            members.push(("properties".into(), J::Obj(fields)));
        }
        if !items.is_empty() {
            members.push(("items".into(), self.child(&items, Position::Items)?));
        }
        self.charge(64)?;
        Ok(J::Obj(members))
    }

    fn child(&mut self, roots: &[Value], position: Position) -> Result<J, Issue> {
        let mut parts = Vec::new();
        for root in roots {
            match self.reader.chain(root, position, &mut self.work) {
                Ok(chain) => parts.extend(chain),
                // In 3.0 an unresolved member affects that member alone. Keep its
                // reference so the writer can refuse it if a value actually uses it.
                Err(Issue::Unreadable) if self.reader.openapi30 && root.get("$ref").is_some() => {
                    self.charge(root.raw().len())?;
                    return Ok(J::Raw(root.raw().to_owned()));
                }
                Err(issue) => return Err(issue),
            }
        }
        self.object(&parts, position)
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
