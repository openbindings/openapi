//! The three schema positions a form reads: its object, each named property, and its
//! items. Resolve references in the client's immutable resource graph, before extracting
//! wire facts. The original schemas remain available for pull and for the client's writer.
use crate::{Error, Message, RefusalClass, analysis, check, form::referenced, projection::J};
use dynamic_openapi_client::{
    Cancellation, Diagnostic, Document, Limits,
    diagnostics::DiagnosticReason,
    exact::{Value, ValueKind},
    schema::{SchemaDescription, SchemaHandle, SchemaProfile, SchemaReason},
};
use openbindings::WorkControl;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Reader<'a> {
    pub document: &'a Document,
    pub limits: &'a Limits,
    pub control: &'a dyn WorkControl,
    pub cancellation: &'a Cancellation,
    pub openapi30: bool,
    pub openapi32: bool,
    /// Whether a 3.0 multipart member's own contentType stands in for its type list
    /// ([`Self::typed_by_part`]). Only a call's reading sets it: the list gives no 3.0
    /// type, so pull and every authoring judgment keep the OA30-017 refusal at the type.
    pub part_types: bool,
}

enum Issue {
    Unreadable(Option<crate::RefusalClass>),
    Detailed(Box<SchemaIssue>),
    Stopped(Error),
}
const DEFECT: Issue = Issue::Unreadable(Some(crate::RefusalClass::Unusable));
const UNSUPPORTED: Issue = Issue::Unreadable(Some(crate::RefusalClass::NotSupported));

pub(crate) struct SchemaIssue {
    pub reason: &'static str,
    pub class: Option<RefusalClass>,
    pub message: Message,
    pub remedy: crate::Remedy,
}

impl SchemaIssue {
    fn issue(
        reason: &'static str,
        class: impl Into<Option<RefusalClass>>,
        message: Message,
        remedy: crate::Remedy,
    ) -> Issue {
        Issue::Detailed(Box::new(Self {
            reason,
            class: class.into(),
            message,
            remedy,
        }))
    }

    fn dialect(pointer: String) -> Issue {
        Self::issue(
            crate::pull::BODY_DIALECT,
            RefusalClass::Unusable,
            dialect_message(&pointer),
            crate::Remedy::description(pointer),
        )
    }

    fn unsupported_dialect(pointer: String) -> Issue {
        Self::issue(
            crate::pull::UNSUPPORTED_DIALECT,
            RefusalClass::NotSupported,
            message!(
                "This implementation cannot inspect the effective form schema dialect at {:?} (OA31-079). Check the declared dialect.",
                pointer
            ),
            crate::Remedy::implementation("the effective form schema dialect"),
        )
    }

    fn empty_types(value: &Value, openapi32: bool) -> Issue {
        let subject = if value.as_bool() == Some(false) {
            "The false form schema at "
        } else {
            "The composed form schema at "
        };
        Self::issue(
            crate::pull::FORM_SCHEMA,
            if openapi32 {
                RefusalClass::CannotBeSent
            } else {
                RefusalClass::Unusable
            },
            message!(
                "{}{:?} admits no JSON type ({}).",
                Message::from(subject),
                value.location().pointer,
                Message::from(if openapi32 { "OA32-020" } else { "OA31-079" })
            ),
            crate::Remedy::description(value.location().pointer),
        )
    }

    fn invalid_type(value: &Value, openapi30: bool) -> Issue {
        let message = message!(
            "The form schema type at {:?} {}",
            value.location().pointer,
            match value.as_str() {
                Some(name) => message!("is {:?}, which is no type name", name),
                None => "names no type".into(),
            }
        );
        let (reason, rule) = if openapi30 {
            (crate::pull::FORM_DECLARATION, " (OA30-017, OA31-023).")
        } else {
            (crate::pull::FORM_SCHEMA, " (OA31-079).")
        };
        Self::issue(
            reason,
            RefusalClass::Unusable,
            message.fixed(rule),
            crate::Remedy::description(value.location().pointer),
        )
    }
}

pub(crate) fn dialect_message(pointer: &str) -> Message {
    message!(
        "The form schema at {:?} has a misplaced dialect declaration (OA31-079). Declare $schema at a schema resource root.",
        pointer
    )
}

impl From<Diagnostic> for Issue {
    fn from(d: Diagnostic) -> Self {
        // A composed schema may declare a dialect only where it starts a resource.
        if let Some(DiagnosticReason::Schema(SchemaReason::InvalidDialectSite)) = d.reason()
            && let Some(at) = d.location()
        {
            return SchemaIssue::dialect(at.pointer.clone());
        }
        analysis::stopped(&d, "description-limit").map_or_else(
            || Self::Unreadable(analysis::declaration_class(&d)),
            Self::Stopped,
        )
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
        adapter_framed: bool,
    },
    Unreadable(Option<crate::RefusalClass>),
    Detailed(Box<SchemaIssue>),
}

#[derive(Default)]
pub(crate) struct Conflict {
    pub property: bool,
    pub items: bool,
    pub identity_issue: Option<Box<SchemaIssue>>,
    /// A 3.0 member reference is checked only when the writer needs it.
    pub unresolved: Option<crate::form::FormProblem>,
}

fn declares_property(schema: &Value) -> bool {
    schema
        .get("properties")
        .is_some_and(|p| p.members().is_some_and(|mut m| m.next().is_some()))
}

const TYPE_NAMES: [&str; 6] = ["null", "string", "number", "boolean", "object", "array"];

fn type_bit(value: &Value, openapi30: bool) -> Result<u8, Issue> {
    let Some(name) = value.as_str().filter(|name| !openapi30 || *name != "null") else {
        return Err(SchemaIssue::invalid_type(value, openapi30));
    };
    TYPE_NAMES
        .iter()
        .position(|&ty| ty == name || (ty == "number" && name == "integer"))
        .map(|index| 1 << index)
        .ok_or_else(|| SchemaIssue::invalid_type(value, openapi30))
}

/// Whether a 3.0 `type` is a list of distinct JSON type names, which 3.0 does not read.
fn listed_names(ty: &Value) -> bool {
    let mut seen = BTreeSet::new();
    ty.elements().is_some_and(|mut names| {
        names.len() > 0
            && names.all(|name| {
                name.as_str().is_some_and(|name| {
                    (name == "integer" || TYPE_NAMES.contains(&name))
                        && seen.insert(name.to_owned())
                })
            })
    })
}

/// The applicators any of which, on a 3.0 member or its body schema, keeps a type list's
/// refusal ([`Reader::typed_by_part`]).
const COMPOSITION: [&str; 4] = ["allOf", "oneOf", "anyOf", "not"];

/// A schema value's authored site: its source and the offset where it starts.
fn site(value: &Value) -> (usize, usize) {
    (value.source_context().id, value.location().start)
}

/// Whether two schema values are the same authored site.
fn same_site(a: &Value, b: &Value) -> bool {
    site(a) == site(b)
}

fn check_child_dialect(schema: &Value) -> Result<(), Issue> {
    if let Some(declaration) = schema.get("$schema") {
        if schema.get("$id").is_none() && !schema.location().pointer.is_empty() {
            return Err(SchemaIssue::dialect(declaration.location().pointer));
        }
        let dialect = declaration.as_str().ok_or(DEFECT)?;
        if !SchemaProfile::supports_json_schema_dialect(dialect) {
            return Err(SchemaIssue::unsupported_dialect(
                declaration.location().pointer,
            ));
        }
    }
    Ok(())
}

impl Reader<'_> {
    /// `parts` is the Encoding Object map of a `multipart/form-data` body, and `None` for any
    /// other media ([`Self::typed_by_part`]).
    pub fn read(
        &self,
        schema: Option<&SchemaDescription>,
        form: bool,
        parts: Option<&Value>,
        budget: &mut usize,
    ) -> Result<Schema, Error> {
        let Some(schema) = schema else {
            return Ok(Schema::Absent);
        };
        let read = (|| {
            self.profile(&schema.profile, &schema.value, Position::Body, form)?;
            if !form || !self.needs_resolution(&schema.value, parts)? {
                return Ok(Schema::Readable {
                    wire: schema.value.clone(),
                    roots: Vec::new(),
                    conflicts: BTreeMap::new(),
                    adapter_framed: false,
                });
            }
            self.resolve(&schema.value, parts, budget)
        })();
        match read {
            Ok(schema) => Ok(schema),
            Err(Issue::Detailed(issue)) => {
                *budget = budget
                    .checked_sub(issue.message.len())
                    .ok_or_else(|| Error::over_results("result-limit"))?;
                Ok(Schema::Detailed(issue))
            }
            Err(Issue::Unreadable(class)) => Ok(Schema::Unreadable(class)),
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
                if SchemaProfile::supports_json_schema_dialect(dialect_uri) {
                    Ok(())
                } else if form && (position != Position::Body || declares_property(value)) {
                    let at = value.get("$schema").unwrap_or_else(|| value.clone());
                    Err(SchemaIssue::unsupported_dialect(at.location().pointer))
                } else {
                    Err(UNSUPPORTED)
                }
            }
            _ => Err(UNSUPPORTED),
        }
    }

    /// Preserve the indexed wire schema without copying in the common inline case.
    fn needs_resolution(&self, root: &Value, parts: Option<&Value>) -> Result<bool, Issue> {
        if referenced(root, self.openapi30)
            || ["allOf", "oneOf", "anyOf"]
                .iter()
                .any(|key| root.get(key).is_some())
        {
            return Ok(true);
        }
        let mut resolve = false;
        let properties = root.get("properties");
        for (name, property) in properties
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten()
        {
            check(self.control)?;
            let items = property.get("items");
            for schema in std::iter::once(&property).chain(items.iter()) {
                if self.openapi30 && schema.get("$ref").is_some() {
                    continue;
                }
                if !self.openapi30 && schema.get("$id").is_some() {
                    check_child_dialect(schema)?;
                }
                if let Some(ty) = schema.get("type") {
                    if self.openapi30 {
                        // OA30-017: a `type` that is not one 3.0 type name makes the form
                        // body unusable, but where the member's own contentType stands in
                        // for a list ([`Self::typed_by_part`]). The resolved view drops it.
                        if type_bit(&ty, true).is_err() {
                            if !(std::ptr::eq(schema, &property)
                                && self.typed_by_part(name, &property, parts))
                            {
                                return Err(SchemaIssue::invalid_type(&ty, true));
                            }
                            resolve = true;
                        }
                    } else if let Some(types) = ty.elements() {
                        for name in types {
                            type_bit(&name, false)?;
                        }
                    } else {
                        type_bit(&ty, false)?;
                    }
                }
            }
            let resolve_facts = |schema: &Value| {
                referenced(schema, self.openapi30)
                    || ["allOf", "oneOf", "anyOf"]
                        .iter()
                        .any(|key| schema.get(key).is_some())
                    || (!self.openapi30
                        && (schema.as_bool() == Some(false)
                            || schema
                                .get("contentEncoding")
                                .as_ref()
                                .is_some_and(crate::form::identity_coding)
                            || schema
                                .get("type")
                                .is_some_and(|t| t.elements().is_some_and(|e| e.len() > 1))))
            };
            resolve |= resolve_facts(&property) || items.as_ref().is_some_and(resolve_facts);
        }
        Ok(resolve)
    }

    /// OA30-016, OA30-017: a 3.0 `type` is one type name, and a list of names gives no row.
    /// In a `multipart/form-data` body (`parts`) a list stands on a member's own inline
    /// schema only where that member's Encoding Object names one concrete `contentType` the
    /// client writes and no `Content-Transfer-Encoding` header
    /// ([`crate::form::declares_part_media`]), which decides its part in place of the list. A
    /// list holding anything but distinct JSON type names, a `format` that is not a string or
    /// marks binary data, a `nullable` that is not a boolean, and `items`, a reference or a
    /// composition, `not` included, beside the list keep the refusal. A reading that is not a
    /// call's ([`Self::part_types`]) keeps it always.
    fn typed_by_part(&self, name: &str, property: &Value, parts: Option<&Value>) -> bool {
        self.openapi30
            && self.part_types
            && property.get("type").is_some_and(|ty| listed_names(&ty))
            && property
                .get("format")
                .is_none_or(|f| f.as_str().is_some_and(|f| !matches!(f, "binary" | "byte")))
            && property
                .get("nullable")
                .is_none_or(|n| n.as_bool().is_some())
            && ["$ref", "items"]
                .iter()
                .chain(&COMPOSITION)
                .all(|key| property.get(key).is_none())
            && crate::form::declares_part_media(parts, name)
    }

    /// The sites of the member schemas whose type list [`Self::typed_by_part`] lets stand:
    /// inline in a body schema that is itself neither a reference nor composed, `not`
    /// included, never one reached through a reference or a composition.
    fn listed(&self, body: &Value, parts: Option<&Value>) -> BTreeSet<(usize, usize)> {
        if parts.is_none()
            || referenced(body, self.openapi30)
            || COMPOSITION.iter().any(|key| body.get(key).is_some())
        {
            return BTreeSet::new();
        }
        let properties = body.get("properties");
        properties
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten()
            .filter(|(name, property)| self.typed_by_part(name, property, parts))
            .map(|(_, property)| site(&property))
            .collect()
    }

    fn handle(&self, value: &Value) -> Result<SchemaHandle, Issue> {
        let id = value.source_context().id;
        self.document
            .resources()
            .find(|r| r.root().source_context().id == id)
            .ok_or(DEFECT)?
            .schema_at(&value.location().pointer)
            .map_err(Issue::from)
    }

    /// Follow static references and allOf for a wildcard body, never properties,
    /// alternative schemas or discriminator branches.
    /// A missing target is distinct from an absent schema. No form inference
    /// is required, and every step shares the same work budget.
    pub fn body_roots(&self, value: &Value, swagger: bool) -> Result<Option<Vec<Value>>, Error> {
        let mut work = self.limits.schema_fact_work;
        let mut read = || -> Result<Vec<Value>, Issue> {
            let mut roots = self.reference_chain(value, Position::Body, &mut work, swagger)?;
            let mut seen = BTreeSet::new();
            let mut at = 0;
            while at < roots.len() {
                let part = &roots[at];
                at += 1;
                if !seen.insert((part.source_context().id, part.location().start)) {
                    continue;
                }
                if let Some(group) = part.get("allOf") {
                    for child in group.elements().ok_or(DEFECT)? {
                        roots.extend(self.reference_chain(
                            &child,
                            Position::Body,
                            &mut work,
                            swagger,
                        )?);
                    }
                }
            }
            Ok(roots)
        };
        match read() {
            Ok(roots) => Ok(Some(roots)),
            Err(Issue::Stopped(error)) => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// A 3.0 Reference Object contributes only its target. In 3.1 all the schema
    /// objects along the chain contribute, with each edge interpreted at its own site.
    fn chain(
        &self,
        value: &Value,
        position: Position,
        work: &mut usize,
    ) -> Result<Vec<Value>, Issue> {
        self.reference_chain(value, position, work, false)
    }

    fn reference_chain(
        &self,
        value: &Value,
        position: Position,
        work: &mut usize,
        swagger: bool,
    ) -> Result<Vec<Value>, Issue> {
        let reference_object = self.openapi30 || swagger;
        let mut value = value.clone();
        let mut seen = BTreeSet::new();
        let mut parts = Vec::new();
        loop {
            check(self.control)?;
            *work = work.checked_sub(1).ok_or_else(|| {
                let maximum = self.limits.schema_fact_work;
                Error::limited(
                    "description-limit",
                    "limits.schema_fact_work",
                    "form schema analysis in steps",
                    maximum,
                    maximum.saturating_add(1),
                )
            })?;
            if !reference_object {
                if position != Position::Body {
                    check_child_dialect(&value)?;
                }
                if value.get("$dynamicRef").is_some() {
                    return Err(UNSUPPORTED);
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
                return Err(DEFECT);
            }
            if seen.len() > self.limits.reference_steps {
                return Err(Error::limited(
                    "description-limit",
                    "limits.reference_steps",
                    "form schema reference traversal in steps",
                    self.limits.reference_steps,
                    seen.len(),
                )
                .into());
            }
            if seen.len() > self.limits.schema_fact_depth {
                return Err(Error::limited(
                    "description-limit",
                    "limits.schema_fact_depth",
                    "form schema reference depth",
                    self.limits.schema_fact_depth,
                    seen.len(),
                )
                .into());
            }
            let handle = self.handle(&value)?;
            let edge = handle.references()?.next().ok_or(DEFECT)?;
            let resolved = edge
                .resolve_static_with_cancellation(self.cancellation)
                .map_err(|diagnostic| {
                    if reference_object
                        || analysis::stopped(&diagnostic, "description-limit").is_some()
                    {
                        return diagnostic.into();
                    }
                    let mut needs = crate::needs::Needs::default();
                    needs.schema_edge(&diagnostic, &edge, crate::Kind::OpenApi31);
                    let Some(message) = needs.sentence() else {
                        return diagnostic.into();
                    };
                    let class = analysis::declaration_class(&diagnostic);
                    let reason = if diagnostic.code()
                        == dynamic_openapi_client::diagnostics::Code::IdentityCollision
                    {
                        "schema-identity-ambiguous"
                    } else if class == Some(RefusalClass::Unusable) && needs.resources.is_empty() {
                        crate::pull::FORM_DECLARATION
                    } else {
                        crate::projection::FORM_UNIMPLEMENTED
                    };
                    let remedy = needs.resources.first().map_or_else(
                        || crate::Remedy::description(edge.authored().location().pointer),
                        |uri| crate::Remedy::resource(uri.clone()),
                    );
                    SchemaIssue::issue(reason, class, message, remedy)
                })?;
            let target = resolved.target();
            if !swagger {
                self.profile(target.profile(), &target.authored(), position, true)?;
            }
            if !reference_object && value.members().is_some_and(|m| m.len() > 1) {
                parts.push(value);
            }
            value = target.authored();
        }
    }

    fn resolve(
        &self,
        root: &Value,
        parts: Option<&Value>,
        budget: &mut usize,
    ) -> Result<Schema, Issue> {
        let mut work = self.limits.schema_fact_work;
        let roots = self.chain(root, Position::Body, &mut work)?;
        // A body schema reached through a reference is not inline, so no member's own
        // contentType stands in for its type list there ([`Self::typed_by_part`]).
        let parts = parts.filter(|_| !referenced(root, self.openapi30));
        // `root` itself already needs resolution; only a reference target is read again.
        if let [only] = roots.as_slice()
            && !same_site(only, root)
            && !self.needs_resolution(only, parts)?
        {
            return Ok(Schema::Readable {
                wire: only.clone(),
                roots,
                conflicts: BTreeMap::new(),
                adapter_framed: false,
            });
        }
        let listed = match roots.as_slice() {
            [only] => self.listed(only, parts),
            _ => BTreeSet::new(),
        };
        let mut remaining = *budget;
        let mut view = View {
            reader: self,
            budget: &mut remaining,
            work,
            conflicts: BTreeMap::new(),
            adapter_framed: false,
            listed,
        };
        let text = view.root(&roots, 0)?.text();
        let wire = Value::parse_with_cancellation(text, self.limits.clone(), self.cancellation)?;
        let View {
            conflicts,
            adapter_framed,
            ..
        } = view;
        *budget = remaining;
        Ok(Schema::Readable {
            wire,
            roots,
            conflicts,
            adapter_framed,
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
    "required",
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
    adapter_framed: bool,
    /// The sites of the 3.0 member schemas whose type list their contentType stands in for.
    listed: BTreeSet<(usize, usize)>,
}
impl View<'_, '_> {
    fn charge(&mut self, bytes: usize) -> Result<(), Issue> {
        *self.budget = self
            .budget
            .checked_sub(bytes)
            .ok_or_else(|| Error::over_results("result-limit"))?;
        Ok(())
    }

    /// Intersect direct and allOf declarations. An alternative supplies a wire
    /// default only when every branch declares the same representation.
    fn root(&mut self, roots: &[Value], depth: usize) -> Result<J, Issue> {
        if depth > self.reader.limits.schema_fact_depth {
            return Err(Error::limited(
                "description-limit",
                "limits.schema_fact_depth",
                "form schema composition depth",
                self.reader.limits.schema_fact_depth,
                depth,
            )
            .into());
        }
        let mut pending = roots.to_vec();
        let mut branches = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(part) = pending.pop() {
            if !seen.insert((part.source_context().id, part.location().start)) {
                continue;
            }
            if let Some(group) = part.get("allOf") {
                for child in group.elements().ok_or(DEFECT)? {
                    pending.extend(self.reader.chain(&child, Position::Body, &mut self.work)?);
                }
            }
            for key in ["anyOf", "oneOf"] {
                if self.reader.openapi32 {
                    break;
                }
                let Some(group) = part.get(key) else { continue };
                let mut common: Option<BTreeMap<String, J>> = None;
                let mut required: Option<BTreeSet<String>> = None;
                for child in group.elements().filter(|v| v.len() > 0).ok_or(DEFECT)? {
                    let roots = self.reader.chain(&child, Position::Body, &mut self.work)?;
                    let view = self.root(&roots, depth + 1)?;
                    let members = match view {
                        J::Obj(ref m) => m.as_slice(),
                        _ => &[],
                    };
                    let member = |key| members.iter().find(|(k, _)| k == key).map(|(_, v)| v);
                    let props: BTreeMap<_, _> = match member("properties") {
                        Some(J::Obj(m)) => m.iter().cloned().collect(),
                        _ => BTreeMap::new(),
                    };
                    if let Some(common) = &mut common {
                        common.retain(|name, held| props.get(name) == Some(held));
                    } else {
                        common = Some(props);
                    }
                    let names: BTreeSet<_> = match member("required") {
                        Some(J::Arr(list)) => list
                            .iter()
                            .filter_map(|v| match v {
                                J::Str(name) => Some(name.clone()),
                                _ => None,
                            })
                            .collect(),
                        _ => BTreeSet::new(),
                    };
                    if let Some(required) = &mut required {
                        required.retain(|name| names.contains(name));
                    } else {
                        required = Some(names);
                    }
                }
                let wire = J::Obj(vec![
                    (
                        "properties".into(),
                        J::Obj(common.unwrap_or_default().into_iter().collect()),
                    ),
                    (
                        "required".into(),
                        J::Arr(
                            required
                                .unwrap_or_default()
                                .into_iter()
                                .map(J::Str)
                                .collect(),
                        ),
                    ),
                ])
                .text();
                self.charge(wire.len())?;
                branches.push(Value::parse_with_cancellation(
                    wire,
                    self.reader.limits.clone(),
                    self.reader.cancellation,
                )?);
            }
            self.charge(64)?;
            branches.push(part);
        }
        self.object(&branches, Position::Body, &mut Conflict::default())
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
        let mut required = BTreeSet::new();
        let mut items = Vec::new();
        for part in parts {
            check(self.reader.control)?;
            match part.kind() {
                ValueKind::Boolean if !self.reader.openapi30 => {
                    if part.as_bool() == Some(false) {
                        return if parts.len() == 1 {
                            Ok(J::Bool(false))
                        } else {
                            Err(DEFECT)
                        };
                    }
                    continue;
                }
                ValueKind::Object => {}
                _ => return Err(DEFECT),
            }
            for &key in KEYWORDS {
                let Some(v) = part.get(key) else { continue };
                match key {
                    "allOf" | "oneOf" | "anyOf" if position == Position::Body => {}
                    "allOf" | "oneOf" | "anyOf" if compose => {}
                    // OA30-017: a `type` that is not one 3.0 type name makes the form body
                    // unusable, but on a member whose contentType stands in for its list
                    // ([`Reader::typed_by_part`]). The client refuses that list, so the
                    // adapter drops it and frames the body.
                    "type" if compose && type_bit(&v, true).is_err() => {
                        if !self.listed.contains(&site(part)) {
                            return Err(SchemaIssue::invalid_type(&v, true));
                        }
                        self.adapter_framed = true;
                    }
                    "type" if compose => {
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
                        for (name, property) in v.members().ok_or(DEFECT)? {
                            check(self.reader.control)?;
                            // JSON escaping can expand one control byte to six bytes.
                            self.charge(name.len().saturating_mul(6).saturating_add(64))?;
                            properties
                                .entry(name.to_owned())
                                .or_default()
                                .push(property);
                        }
                    }
                    "required" if position == Position::Body => {
                        for item in v.elements().into_iter().flatten() {
                            check(self.reader.control)?;
                            if let Some(name) = item.as_str()
                                && !required.contains(name)
                            {
                                self.charge(name.len().saturating_mul(6).saturating_add(64))?;
                                required.insert(name.to_owned());
                            }
                        }
                    }
                    "items" if position == Position::Property => items.push(v),
                    "properties" | "items" | "required" => {}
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
                                return Err(UNSUPPORTED);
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
        if !required.is_empty() {
            members.push((
                "required".into(),
                J::Arr(required.into_iter().map(J::Str).collect()),
            ));
        }
        if !properties.is_empty() {
            let mut fields = Vec::with_capacity(properties.len());
            for (name, roots) in properties {
                let mut conflict = Conflict::default();
                let property = self.child(&roots, Position::Property, &mut conflict)?;
                if conflict.property
                    || conflict.items
                    || conflict.unresolved.is_some()
                    || conflict.identity_issue.is_some()
                {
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

    /// Intersect the types of reference targets and allOf entries. Within each
    /// anyOf or oneOf, union the types first. Items and coding annotations are
    /// collected at the original locations before writing the compact wire view.
    fn child31(&mut self, roots: &[Value], position: Position) -> Result<J, Issue> {
        const ALL: u8 = (1 << TYPE_NAMES.len()) - 1;
        enum Step {
            Read(Value, usize),
            Combine(usize, bool),
        }
        let mut pending = vec![Step::Combine(roots.len(), false)];
        pending.extend(roots.iter().cloned().map(|v| Step::Read(v, 0)));
        let mut scheduled = roots.len();
        let mut composed = false;
        let mut masks = Vec::new();
        let mut items = Vec::new();
        let mut members = BTreeMap::<String, J>::new();
        while let Some(step) = pending.pop() {
            match step {
                Step::Combine(count, union) => {
                    let group = masks.drain(masks.len() - count..);
                    let mask = if union {
                        group.fold(0, |a, b| a | b)
                    } else {
                        group.fold(ALL, |a, b| a & b)
                    };
                    masks.push(mask);
                }
                Step::Read(root, depth) => {
                    scheduled -= 1;
                    if depth > self.reader.limits.schema_fact_depth {
                        return Err(Error::limited(
                            "description-limit",
                            "limits.schema_fact_depth",
                            "form schema composition depth",
                            self.reader.limits.schema_fact_depth,
                            depth,
                        )
                        .into());
                    }
                    let chain = self.reader.chain(&root, position, &mut self.work)?;
                    let mut direct = ALL;
                    let mut groups = Vec::new();
                    for part in chain {
                        if let Some(b) = part.as_bool() {
                            if !b {
                                direct = 0;
                            }
                            continue;
                        }
                        if !crate::form::indexed(&part, false, part.location().pointer.is_empty()) {
                            return Err(DEFECT);
                        }
                        if let Some(t) = part.get("type") {
                            direct &= if let Some(mut names) = t.elements() {
                                names.try_fold(0, |bits, name| {
                                    Ok::<_, Issue>(bits | type_bit(&name, false)?)
                                })?
                            } else {
                                type_bit(&t, false)?
                            };
                        }
                        if let Some(coding) = part.get("contentEncoding") {
                            let coding_name = coding
                                .as_str()
                                .filter(|s| analysis::token(s))
                                .ok_or(DEFECT)?;
                            let value = J::Str(coding_name.to_owned());
                            if let Some(J::Str(previous)) = members.get("contentEncoding")
                                && !previous.eq_ignore_ascii_case(coding_name)
                            {
                                return Err(DEFECT);
                            }
                            members.insert("contentEncoding".into(), value);
                            if crate::form::identity_coding(&coding) {
                                self.adapter_framed = true;
                            }
                        }
                        if part
                            .get("format")
                            .is_some_and(|v| v.as_str() == Some("binary"))
                        {
                            members.insert("format".into(), J::Str("binary".into()));
                        }
                        // Pull only needs the annotation's presence for its binary spelling notice.
                        if part.get("contentMediaType").is_some() {
                            members.insert("contentMediaType".into(), J::Bool(true));
                        }
                        for key in ["prefixItems", "not", "if", "then", "else"] {
                            if part.get(key).is_some() {
                                members.insert(key.into(), J::Bool(true));
                            }
                        }
                        if position == Position::Property
                            && !(self.reader.openapi32 && part.get("prefixItems").is_some())
                            && let Some(v) = part.get("items")
                        {
                            items.push(v);
                        }
                        for key in ["allOf", "anyOf", "oneOf"] {
                            if let Some(v) = part.get(key) {
                                let count = v.elements().ok_or(DEFECT)?.len();
                                scheduled = scheduled.saturating_add(count);
                                if scheduled > self.work {
                                    let maximum = self.reader.limits.schema_fact_work;
                                    let actual = maximum.saturating_add(scheduled - self.work);
                                    return Err(Error::limited(
                                        "description-limit",
                                        "limits.schema_fact_work",
                                        "form schema composition in steps",
                                        maximum,
                                        actual,
                                    )
                                    .into());
                                }
                                groups.push((key != "allOf", v));
                                composed = true;
                            }
                        }
                    }
                    masks.push(direct);
                    pending.push(Step::Combine(groups.len() + 1, false));
                    for (union, group) in groups {
                        let children = group.elements().ok_or(DEFECT)?;
                        pending.push(Step::Combine(children.len(), union));
                        pending.extend(children.map(|v| Step::Read(v, depth + 1)));
                    }
                }
            }
        }
        if composed {
            self.adapter_framed = true;
            // These assertions do not narrow the wire facts in OA31-079.
            // The adapter frames this member using the composed type below.
            for key in ["not", "if", "then", "else", "prefixItems"] {
                members.remove(key);
            }
        }
        let mask = masks[0];
        if mask == 0 {
            return Err(SchemaIssue::empty_types(&roots[0], self.reader.openapi32));
        }
        if mask != ALL {
            let mut names: Vec<_> = TYPE_NAMES
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, name)| J::Str((*name).into()))
                .collect();
            let ty = if names.len() == 1 {
                names.pop().unwrap()
            } else {
                J::Arr(names)
            };
            members.insert("type".into(), ty);
        }
        if !items.is_empty() {
            members.insert("items".into(), self.child31(&items, Position::Items)?);
        }
        self.charge(256)?;
        Ok(J::Obj(members.into_iter().collect()))
    }

    fn child(
        &mut self,
        roots: &[Value],
        position: Position,
        conflict: &mut Conflict,
    ) -> Result<J, Issue> {
        if !self.reader.openapi30 {
            return match self.child31(roots, position) {
                Err(Issue::Detailed(issue)) if issue.reason == "schema-identity-ambiguous" => {
                    conflict.identity_issue = Some(issue);
                    self.adapter_framed = true;
                    Ok(J::Obj(Vec::new()))
                }
                result => result,
            };
        }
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
                            // A listed site stands only as the member's own schema, never
                            // one a sibling, `items` or `allOf` reaches through a reference.
                            if (depth > 0 || !same_site(&part, &root))
                                && self.listed.contains(&site(&part))
                                && let Some(ty) = part.get("type")
                            {
                                return Err(SchemaIssue::invalid_type(&ty, true));
                            }
                            self.adapter_framed |=
                                part.get("anyOf").is_some() || part.get("oneOf").is_some();
                            if let Some(all_of) = part.get("allOf") {
                                self.adapter_framed = true;
                                let children = all_of.elements().ok_or(DEFECT)?;
                                let maximum = self.reader.limits.schema_fact_depth;
                                if depth >= maximum {
                                    return Err(Error::limited(
                                        "description-limit",
                                        "limits.schema_fact_depth",
                                        "form schema composition depth",
                                        maximum,
                                        depth.saturating_add(1),
                                    )
                                    .into());
                                }
                                let scheduled = children.len().saturating_add(pending.len());
                                if scheduled > self.work {
                                    let maximum = self.reader.limits.schema_fact_work;
                                    let actual = maximum.saturating_add(scheduled - self.work);
                                    return Err(Error::limited(
                                        "description-limit",
                                        "limits.schema_fact_work",
                                        "form schema composition in steps",
                                        maximum,
                                        actual,
                                    )
                                    .into());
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
                Err(Issue::Unreadable(class))
                    if self.reader.openapi30 && root.get("$ref").is_some() =>
                {
                    conflict.unresolved = Some(crate::form::FormProblem::unresolved(class));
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
