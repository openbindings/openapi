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

    fn invalid_type(value: &Value) -> Issue {
        let message = message!(
            "The form schema type at {:?} {}",
            value.location().pointer,
            match value.as_str() {
                Some(name) => message!("is {:?}, which is no type name", name),
                None => "names no type".into(),
            }
        );
        Self::issue(
            crate::pull::FORM_SCHEMA,
            RefusalClass::Unusable,
            message.fixed(" (OA31-079)."),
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
    /// Where the schema that gives no default media type is written.
    pub at: String,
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

/// The bit of a 3.1 or 3.2 `type` name.
fn type_bit(value: &Value) -> Result<u8, Issue> {
    value
        .as_str()
        .and_then(type_index)
        .map(|index| 1 << index)
        .ok_or_else(|| SchemaIssue::invalid_type(value))
}

fn type_index(name: &str) -> Option<usize> {
    TYPE_NAMES
        .iter()
        .position(|&ty| ty == name || (ty == "number" && name == "integer"))
}

/// Whether a 3.0 `type` is the one type name OAS 3.0.4 admits. Any other gives no row of
/// OA30-016's table, so the member's value or `contentType` decides its media type.
fn type_name30(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|name| name != "null" && type_index(name).is_some())
}

/// Whether two schema values are the same authored site.
fn same_site(a: &Value, b: &Value) -> bool {
    let site = |value: &Value| (value.source_context().id, value.location().start);
    site(a) == site(b)
}

/// One step from a value into it.
#[derive(Clone)]
pub(crate) enum Step {
    Member(String),
    Item(usize),
}

/// What an object schema says of the member `name`. One that `patternProperties` could declare
/// too is not looked up there.
fn declared_member(schema: &Value, name: &str) -> Option<Value> {
    let own = schema.get("properties").and_then(|p| p.get(name));
    own.or_else(|| {
        schema
            .get("additionalProperties")
            .filter(|_| schema.get("patternProperties").is_none())
    })
}

/// A schema that admits no array says nothing of an array's items (OA32-020).
fn admits_array(schema: &Value) -> bool {
    let array = |ty: &Value| ty.as_str() == Some("array");
    (schema.get("type"))
        .is_none_or(|ty| array(&ty) || ty.elements().is_some_and(|mut t| t.any(|t| array(&t))))
}

/// No coding where the schemas cannot be read, except for a limit or a cancellation.
fn undeclared(read: Result<(bool, bool), Issue>) -> Result<(bool, bool), Error> {
    match read {
        Err(Issue::Stopped(error)) => Err(error),
        read => Ok(read.unwrap_or_default()),
    }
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
    /// `multipart` says whether the schema is a `multipart/form-data` body's.
    pub fn read(
        &self,
        schema: Option<&SchemaDescription>,
        form: bool,
        multipart: bool,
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
                    adapter_framed: false,
                });
            }
            self.resolve(&schema.value, multipart, budget)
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
    fn needs_resolution(&self, root: &Value) -> Result<bool, Issue> {
        if referenced(root, self.openapi30)
            || ["allOf", "oneOf", "anyOf"]
                .iter()
                .any(|key| root.get(key).is_some())
        {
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
            for schema in std::iter::once(&property).chain(items.iter()) {
                if self.openapi30 && schema.get("$ref").is_some() {
                    continue;
                }
                if !self.openapi30 && schema.get("$id").is_some() {
                    check_child_dialect(schema)?;
                }
                if let Some(ty) = schema.get("type") {
                    if self.openapi30 {
                        // The client refuses such a `type`, and the resolved view drops it.
                        resolve |= !type_name30(&ty);
                    } else if let Some(types) = ty.elements() {
                        for name in types {
                            type_bit(&name)?;
                        }
                    } else {
                        type_bit(&ty)?;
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
    pub fn body_roots(&self, value: &Value) -> Result<Option<Vec<Value>>, Error> {
        let mut work = self.limits.schema_fact_work;
        let mut read = || -> Result<Vec<Value>, Issue> {
            let mut roots = self.chain(value, Position::Body, &mut work)?;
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
                        roots.extend(self.chain(&child, Position::Body, &mut work)?);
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

    /// The schemas that `$ref`, `allOf`, `anyOf` and `oneOf` reach from `found`, itself included.
    fn alternatives(
        &self,
        found: Vec<Value>,
        position: Position,
        work: &mut usize,
    ) -> Result<Vec<Value>, Issue> {
        let (mut out, mut pending, mut seen) = (Vec::new(), found, BTreeSet::new());
        while let Some(next) = pending.pop() {
            for part in self.chain(&next, position, work)? {
                if !seen.insert((part.source_context().id, part.location().start)) {
                    continue;
                }
                for group in ["allOf", "anyOf", "oneOf"] {
                    if let Some(group) = part.get(group) {
                        pending.extend(group.elements().ok_or(DEFECT)?);
                    }
                }
                out.push(part);
            }
        }
        Ok(out)
    }

    /// Whether the schemas `found` for one value declare a `contentEncoding`, and whether those of
    /// its items do. A schema that cannot be read declares none, so that what depends on a coding
    /// is refused. Every step is taken from `work`.
    pub fn declares_coding(
        &self,
        found: Vec<Value>,
        work: &mut usize,
    ) -> Result<(bool, bool), Error> {
        let coded =
            |parts: &[Value]| (parts.iter()).any(|part| part.get("contentEncoding").is_some());
        undeclared((|| {
            let parts = self.alternatives(found, Position::Property, work)?;
            let items = parts.iter().filter_map(|part| part.get("items")).collect();
            let items = self.alternatives(items, Position::Items, work)?;
            Ok((coded(&parts), coded(&items)))
        })())
    }

    /// [`Self::declares_coding`] for the member `name` of the form schema `form`. A member that
    /// `patternProperties` could declare too is not looked up there.
    pub fn member_coding(
        &self,
        form: &Value,
        name: &str,
        work: &mut usize,
    ) -> Result<(bool, bool), Error> {
        let roots = match self.alternatives(vec![form.clone()], Position::Body, work) {
            Ok(roots) => roots,
            Err(issue) => return undeclared(Err(issue)),
        };
        let declared = roots.iter().filter_map(|root| declared_member(root, name));
        self.declares_coding(declared.collect(), work)
    }

    /// Whether a schema of the value at `steps` declares a `contentEncoding`. `whole` describes the
    /// value that the steps start from, and `each` every item of it.
    pub fn codes(
        &self,
        whole: Option<&Value>,
        each: Option<&Value>,
        steps: &[Step],
        work: &mut usize,
    ) -> Result<bool, Error> {
        let mut found: Vec<_> = whole.cloned().into_iter().collect();
        let mut each = each.cloned();
        for step in steps {
            // It describes the items of the body alone, and none further in.
            let each = each.take();
            let parts = match self.alternatives(found, Position::Body, work) {
                Ok(parts) => parts,
                Err(issue) => return undeclared(Err(issue)).map(|(own, _)| own),
            };
            found = match step {
                Step::Member(name) => {
                    (parts.iter().filter_map(|part| declared_member(part, name))).collect()
                }
                Step::Item(index) => (parts.iter().filter(|part| admits_array(part)))
                    .filter_map(|list| {
                        let own = list.get("prefixItems").and_then(|items| items.at(*index));
                        own.or_else(|| list.get("items"))
                    })
                    .chain(each)
                    .collect(),
            };
        }
        Ok(self.declares_coding(found, work)?.0)
    }

    /// Whether the `schema` of a `Content-Transfer-Encoding` header lists several codings and not
    /// `7bit`, which a part without the header has. One that cannot be read lists none.
    pub fn lists_codings(&self, schema: Value, work: &mut usize) -> Result<bool, Error> {
        let parts = match self.alternatives(vec![schema], Position::Property, work) {
            Err(Issue::Stopped(error)) => return Err(error),
            parts => parts.unwrap_or_default(),
        };
        let mut codings = BTreeSet::new();
        for part in parts {
            let listed = part.get("enum");
            let listed = listed.as_ref().and_then(Value::elements);
            let all = part
                .get("const")
                .into_iter()
                .chain(listed.into_iter().flatten());
            codings.extend(all.filter_map(|c| c.as_str().map(str::to_ascii_lowercase)));
        }
        Ok(codings.len() > 1 && !codings.contains("7bit"))
    }

    /// A Swagger 2.0 body schema's root and those reached through `$ref` and `allOf`, and
    /// whether every reference there resolves (OA20-048).
    pub fn swagger_roots(&self, value: &Value) -> Result<(Vec<Value>, bool), Error> {
        let mut work = self.limits.schema_fact_work;
        let (mut roots, mut resolved) = (Vec::new(), true);
        let mut seen = BTreeSet::new();
        let mut pending = vec![value.clone()];
        while let Some(next) = pending.pop() {
            let parts = match self.reference_chain(&next, Position::Body, &mut work, true) {
                Ok(parts) => parts,
                Err(Issue::Stopped(error)) => return Err(error),
                Err(_) => {
                    resolved = false;
                    continue;
                }
            };
            for part in parts {
                if !seen.insert((part.source_context().id, part.location().start)) {
                    continue;
                }
                pending.extend(
                    part.get("allOf")
                        .iter()
                        .flat_map(|a| a.elements().into_iter().flatten()),
                );
                roots.push(part);
            }
        }
        Ok((roots, resolved))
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

    fn resolve(&self, root: &Value, multipart: bool, budget: &mut usize) -> Result<Schema, Issue> {
        let mut work = self.limits.schema_fact_work;
        let roots = self.chain(root, Position::Body, &mut work)?;
        // `root` itself already needs resolution; only a reference target is read again.
        if let [only] = roots.as_slice()
            && !same_site(only, root)
            && !self.needs_resolution(only)?
        {
            return Ok(Schema::Readable {
                wire: only.clone(),
                roots,
                conflicts: BTreeMap::new(),
                adapter_framed: false,
            });
        }
        let mut remaining = *budget;
        let mut view = View {
            reader: self,
            budget: &mut remaining,
            work,
            conflicts: BTreeMap::new(),
            adapter_framed: false,
            multipart,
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
    multipart: bool,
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
        let mut no_type_default = false;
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
                    // The client refuses such a `type`, so the adapter drops it and frames the
                    // body. A multipart member's list gives it no default (OA30-017).
                    "type" if compose && !type_name30(&v) => {
                        no_type_default |= self.multipart && v.kind() == ValueKind::Array;
                        self.adapter_framed = true;
                    }
                    "type" if compose => {
                        let previous = facts.get(key).and_then(Value::as_str);
                        match (previous, v.as_str()) {
                            (None, _) | (Some("number"), Some("integer")) => {
                                facts.insert(key, v);
                            }
                            (Some("integer"), Some("number")) => {}
                            (left, right) => no_type_default |= left != right,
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
        let no_default = no_type_default
            || (format_rows == [true, true]
                && facts.get("type").and_then(Value::as_str) == Some("string"));
        if no_default && let Some(part) = parts.first() {
            conflict.at = part.location().pointer;
        }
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
            /// How many masks, whether as a union, and for a whole schema how many `items` were
            /// found before it.
            Combine(usize, bool, Option<usize>),
        }
        let mut pending = vec![Step::Combine(roots.len(), false, None)];
        pending.extend(roots.iter().cloned().map(|v| Step::Read(v, 0)));
        let mut scheduled = roots.len();
        let mut composed = false;
        let mut masks = Vec::new();
        let mut items = Vec::new();
        let mut members = BTreeMap::<String, J>::new();
        while let Some(step) = pending.pop() {
            match step {
                Step::Combine(count, union, found) => {
                    let group = masks.drain(masks.len() - count..);
                    let mask = if union {
                        group.fold(0, |a, b| a | b)
                    } else {
                        group.fold(ALL, |a, b| a & b)
                    };
                    // A schema that admits no array says nothing of an array's items (OA32-020).
                    if let Some(found) = found
                        && !TYPE_NAMES
                            .iter()
                            .enumerate()
                            .any(|(i, name)| *name == "array" && mask & (1 << i) != 0)
                    {
                        items.truncate(found);
                    }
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
                    let found = items.len();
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
                                    Ok::<_, Issue>(bits | type_bit(&name)?)
                                })?
                            } else {
                                type_bit(&t)?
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
                    pending.push(Step::Combine(groups.len() + 1, false, Some(found)));
                    for (union, group) in groups {
                        let children = group.elements().ok_or(DEFECT)?;
                        pending.push(Step::Combine(children.len(), union, None));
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
