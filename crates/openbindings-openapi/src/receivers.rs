//! Optional, read-only discovery of provider-initiated operations.
//!
//! The inventory records declarations and methods, independent of which Paths
//! operations this adapter could bind. It does not assess value shapes, produce
//! dependencies, evaluate callback URLs or register a receiver. Treat all names,
//! pointers and expressions as untrusted source text.
//!
//! Inline webhooks named with an `x-` prefix can be enumerated. The current
//! client does not index those webhooks as typed reference sites. A reference
//! there can be deferred with [`Code::WrongReferenceKind`] even when its target
//! exists. That finding alone does not establish a source defect.
use crate::{
    Cancellation, Error, ErrorKind, JsonValue, Kind, OpenApi, Remedy, WorkControl, analysis, check,
};
use dynamic_openapi_client::{
    Diagnostic, Document,
    diagnostics::Code,
    exact::{Value, ValueKind},
    graph::{ReferenceKind, ResolvedReference, ResourceHandle},
    inspect::Method,
};
use std::collections::{BTreeMap, VecDeque};

/// Location in this reading only. No retrieval URL or source bytes are included.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Site {
    /// Ordinal in the admitted graph, zero for the entry. Repeated identities
    /// coalesced during admission share one ordinal.
    pub resource: usize,
    /// Escaped JSON Pointer in that resource.
    pub pointer: String,
}

/// A callback's enclosing operation. The same operation may occur at several mounts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Parent {
    /// Operation in the entry's Paths, regardless of binding eligibility.
    Path {
        /// Mounted path.
        path: String,
        /// Exact wire method.
        method: String,
        /// Operation Object, possibly in another resource.
        site: Site,
    },
    /// Index of the enclosing receiver method in this inventory.
    Receiver(usize),
}

/// One webhook name or one use of a named callback, including unresolved uses.
#[derive(Debug, Eq, PartialEq)]
pub struct Declaration {
    /// Name exactly as written.
    pub name: String,
    /// Location of the name's value at the use site.
    pub site: Site,
    /// Absent for a top-level webhook.
    pub parent: Option<Parent>,
}

/// One method declaration, without any claim that a binding can be projected.
#[derive(Debug, Eq, PartialEq)]
pub struct Receiver {
    /// Index in [`Inventory::declarations`].
    pub declaration: usize,
    /// Callback key as written, absent for webhooks. Never evaluated.
    pub expression: Option<String>,
    /// Path Item use site, including when it is a reference.
    pub path_item: Site,
    /// Path-level parameters, potentially inherited from a referenced Path Item.
    /// This identifies the declaration only, before applying operation overrides.
    pub path_parameters: Option<Site>,
    /// Operation-level parameters, if declared. Values remain unassessed.
    pub operation_parameters: Option<Site>,
    /// Exact HTTP method token.
    pub method: String,
    /// Operation Object after resolving Path Item references.
    pub site: Site,
}

/// A site where discovery could not determine all methods or nested callbacks.
#[derive(Debug, Eq, PartialEq)]
pub struct Deferred {
    /// Index in [`Inventory::declarations`] when known.
    pub declaration: Option<usize>,
    /// Failing location, or the use site if no closer location was available.
    pub site: Site,
    /// Client diagnostic category. A cycle also covers repeated nested operations.
    pub code: Code,
}

/// A snapshot in source order, webhooks before Paths, nested callbacks breadth first.
/// Indices are local to this report. Never use them as durable correspondence keys.
#[derive(Debug, Eq, PartialEq)]
pub struct Inventory {
    /// The admitted first-party kind label.
    pub kind: &'static str,
    /// Named declarations, independent of the number of methods.
    pub declarations: Vec<Declaration>,
    /// Discovered methods. Value contracts and deployment remain unassessed.
    pub methods: Vec<Receiver>,
    /// Nonempty means discovery is partial. A site's absence then proves nothing.
    pub deferred: Vec<Deferred>,
}

struct Control<'a>(&'a Cancellation);
impl WorkControl for Control<'_> {
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

impl<T> OpenApi<T> {
    /// Inspect an OpenAPI 3.x source using only supplied resources. No transport,
    /// invocation or context is required. For a bounded summary see
    /// [`Self::receiver_notice`].
    ///
    /// The source and graph admission limits apply. The walk separately charges
    /// descriptor work for visited entries and resolved layers, operations for
    /// receiver methods, and result bytes for rows and retained text.
    /// A failed resolution charges the full reference hop allowance because
    /// the client does not return its partial chain.
    /// Cancellation or aggregate exhaustion discards the report.
    /// Local resolution failures leave other sites visible.
    ///
    /// # Errors
    /// Unsupported for Swagger 2.0 or an unknown kind. Also returns admission,
    /// cancellation and resource-limit errors.
    pub fn receivers(
        &self,
        kind: &str,
        data: &JsonValue,
        cancel: &Cancellation,
    ) -> Result<Inventory, Error> {
        let graph = self.receiver_graph(kind, data, cancel)?;
        inventory(
            &graph,
            &self.options,
            &Control(cancel),
            self.options.result_bytes,
        )
    }

    pub(crate) fn receiver_graph(
        &self,
        kind: &str,
        data: &JsonValue,
        cancel: &Cancellation,
    ) -> Result<std::sync::Arc<analysis::SourceGraph>, Error> {
        let control = Control(cancel);
        check(&control)?;
        let kind = Kind::from_label(kind)
            .filter(|k| *k != Kind::Swagger20)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Unsupported,
                    "unsupported-kind",
                    Remedy::implementation("receiver discovery for this kind"),
                )
            })?;
        if data.bytes().len() > self.options.source_bytes {
            return Err(Error::limited(
                "source-limit",
                "source_bytes",
                "source data in bytes",
                self.options.source_bytes,
                data.bytes().len(),
            ));
        }
        // A batch of pulls can have evicted this source. On a miss read
        // only the description graph, without preparing operations again
        // or replacing the last successfully prepared source.
        if let Ok(cache) = self.cached.lock()
            && let Some(prepared) = cache.as_ref()
            && prepared.kind == kind
            && prepared.source_text.as_ref() == data.text()
        {
            return Ok(prepared.graph.clone());
        }
        analysis::admit(kind, data, &self.options, &control, cancel)
    }
}

/// Inspect the exact graph used by this pull without re-admitting its sources.
pub(crate) fn inventory(
    graph: &analysis::SourceGraph,
    options: &crate::Options,
    control: &dyn WorkControl,
    bytes: usize,
) -> Result<Inventory, Error> {
    let kind = graph.kind;
    let doc = &graph.document;
    let limits = options.description_limits();
    let mut scan = Scan {
        kind,
        doc,
        control,
        work: limits.descriptor_work,
        operations: limits.operations,
        reference_steps: limits.reference_steps,
        steps: 0,
        bytes,
        resources: doc
            .resources()
            .enumerate()
            .map(|(i, r)| (r.root().source_context().id, (i, r)))
            .collect(),
        pending: VecDeque::new(),
        report: Inventory {
            kind: kind.label(),
            declarations: vec![],
            methods: vec![],
            deferred: vec![],
        },
    };
    scan.run()?;
    check(control)?;
    Ok(scan.report)
}

struct Scan<'a> {
    kind: Kind,
    doc: &'a Document,
    control: &'a dyn WorkControl,
    work: usize,
    operations: usize,
    reference_steps: usize,
    steps: usize,
    bytes: usize,
    resources: BTreeMap<usize, (usize, ResourceHandle)>,
    pending: VecDeque<(usize, Value)>,
    report: Inventory,
}

enum Mount<'a> {
    Path(&'a str),
    Receiver(usize, Option<&'a str>),
}
impl Mount<'_> {
    fn declaration(&self) -> Option<usize> {
        match self {
            Self::Path(_) => None,
            Self::Receiver(id, _) => Some(*id),
        }
    }
}

impl Scan<'_> {
    fn tick(&mut self) -> Result<(), Error> {
        self.spend(1)
    }
    fn spend(&mut self, steps: usize) -> Result<(), Error> {
        check(self.control)?;
        if steps > self.work - self.steps {
            return Err(Error::limited(
                "description-limit",
                "limits.descriptor_work",
                "receiver discovery",
                self.work,
                self.steps.saturating_add(steps),
            ));
        }
        self.steps += steps;
        Ok(())
    }
    fn charge<R>(&mut self, text: usize) -> Result<(), Error> {
        self.bytes = self
            .bytes
            .checked_sub(size_of::<R>().saturating_add(text))
            .ok_or_else(|| Error::over_results("result-limit"))?;
        Ok(())
    }
    fn site(&self, value: &Value) -> Site {
        Site {
            resource: self.resources[&value.source_context().id].0,
            pointer: value.location().pointer,
        }
    }
    fn defer(&mut self, declaration: Option<usize>, site: Site, code: Code) -> Result<(), Error> {
        self.charge::<Deferred>(site.pointer.len())?;
        self.report.deferred.push(Deferred {
            declaration,
            site,
            code,
        });
        Ok(())
    }
    fn failure(
        &mut self,
        declaration: Option<usize>,
        at: &Value,
        error: &Diagnostic,
    ) -> Result<(), Error> {
        let site = error
            .source_context()
            .zip(error.location())
            .and_then(|(src, loc)| {
                Some(Site {
                    resource: self.resources.get(&src.id)?.0,
                    pointer: loc.pointer.clone(),
                })
            })
            .unwrap_or_else(|| self.site(at));
        self.defer(declaration, site, error.code())
    }
    fn run(&mut self) -> Result<(), Error> {
        let root = self.doc.root();
        if let Some(hooks) = root.get("webhooks") {
            if let Some(entries) = hooks.members().filter(|_| self.kind != Kind::OpenApi30) {
                for (name, item) in entries {
                    self.tick()?;
                    let id = self.declare(name, &item, None)?;
                    self.item(&item, Mount::Receiver(id, None))?;
                }
            } else {
                self.defer(None, self.site(&hooks), Code::InvalidDeclaration)?;
            }
        }
        if let Some(paths) = root.get("paths") {
            if let Some(entries) = paths.members() {
                for (path, item) in entries {
                    self.tick()?;
                    if path.starts_with('/') {
                        self.item(&item, Mount::Path(path))?;
                    } else if !path.starts_with("x-") {
                        self.defer(None, self.site(&item), Code::InvalidDeclaration)?;
                    }
                }
            } else {
                self.defer(None, self.site(&paths), Code::InvalidDeclaration)?;
            }
        }
        while let Some((id, callbacks)) = self.pending.pop_front() {
            self.callbacks(&callbacks, Parent::Receiver(id))?;
        }
        Ok(())
    }
    fn declare(
        &mut self,
        name: &str,
        value: &Value,
        parent: Option<&Parent>,
    ) -> Result<usize, Error> {
        let site = self.site(value);
        let extra = match parent {
            Some(Parent::Path { path, method, site }) => {
                path.len() + method.len() + site.pointer.len()
            }
            _ => 0,
        };
        self.charge::<Declaration>(site.pointer.len() + name.len() + extra)?;
        let index = self.report.declarations.len();
        self.report.declarations.push(Declaration {
            name: name.into(),
            site,
            parent: parent.cloned(),
        });
        Ok(index)
    }
    fn resolve(&self, value: &Value, kind: ReferenceKind) -> Result<ResolvedReference, Diagnostic> {
        let resource = &self.resources[&value.source_context().id].1;
        let site = resource.protocol_at(&value.location().pointer, kind)?;
        self.doc.resolve_protocol(&site)
    }
    fn callbacks(&mut self, callbacks: &Value, parent: Parent) -> Result<(), Error> {
        let Some(entries) = callbacks.members() else {
            let declaration = match parent {
                Parent::Receiver(index) => Some(self.report.methods[index].declaration),
                Parent::Path { .. } => None,
            };
            return self.defer(declaration, self.site(callbacks), Code::InvalidDeclaration);
        };
        for (name, obj) in entries {
            self.tick()?;
            let id = self.declare(name, &obj, Some(&parent))?;
            let callback = if obj.get("$ref").is_some() {
                match self.resolve(&obj, ReferenceKind::Callback) {
                    Ok(found) => {
                        self.spend(found.chain.len())?;
                        found.target
                    }
                    Err(e) => {
                        self.spend(self.reference_steps)?;
                        self.failure(Some(id), &obj, &e)?;
                        continue;
                    }
                }
            } else {
                obj
            };
            if let Some(expressions) = callback.members() {
                for (key, item) in expressions {
                    self.tick()?;
                    if !key.starts_with("x-") {
                        self.item(&item, Mount::Receiver(id, Some(key)))?;
                    }
                }
            } else {
                self.defer(Some(id), self.site(&callback), Code::InvalidDeclaration)?;
            }
        }
        Ok(())
    }

    fn item(&mut self, item: &Value, mount: Mount<'_>) -> Result<(), Error> {
        let id = mount.declaration();
        let mut conflicts = std::collections::BTreeSet::new();
        let chain = if item.get("$ref").is_some() {
            match self.resolve(item, ReferenceKind::PathItem) {
                Err(e) => {
                    self.spend(self.reference_steps)?;
                    return self.failure(id, item, &e);
                }
                Ok(found) => {
                    for conflict in found.path_item_conflicts {
                        self.tick()?;
                        conflicts.insert(conflict.method.as_str().to_owned());
                        self.failure(id, item, &conflict.diagnostic)?;
                    }
                    found.chain
                }
            }
        } else {
            vec![item.clone()]
        };
        // A shared-field conflict already refuses the chain during resolution.
        // Keep the declaration site even if the operation lives on a different layer.
        let mut path_parameters = None;
        let mut connect = false;
        for layer in &chain {
            self.tick()?;
            // The client's callable method index deliberately omits CONNECT,
            // so its conflict list omits this method as well.
            if self.kind == Kind::OpenApi32
                && let Some(op) = layer
                    .get("additionalOperations")
                    .and_then(|a| a.get("CONNECT"))
            {
                if connect && conflicts.insert("CONNECT".to_owned()) {
                    self.defer(id, self.site(&op), Code::AmbiguousReference)?;
                }
                connect = true;
            }
            if let Some(parameters) = layer.get("parameters") {
                path_parameters = Some(self.site(&parameters));
            }
        }
        for layer in chain {
            let Some(fields) = layer.members() else {
                return self.defer(id, self.site(&layer), Code::InvalidDeclaration);
            };
            for (key, value) in fields {
                self.tick()?;
                match key {
                    "additionalOperations" if self.kind == Kind::OpenApi32 => {
                        let Some(operations) = value.members() else {
                            self.defer(id, self.site(&value), Code::InvalidDeclaration)?;
                            continue;
                        };
                        for (token, operation) in operations {
                            self.tick()?;
                            if !matches!(Method::from_token(token), Ok(Method::Extension(_))) {
                                self.defer(id, self.site(&operation), Code::InvalidDeclaration)?;
                            } else if !conflicts.contains(token) {
                                self.operation(
                                    &mount,
                                    item,
                                    path_parameters.as_ref(),
                                    token,
                                    &operation,
                                )?;
                            }
                        }
                    }
                    "parameters" | "servers" | "summary" | "description" | "$ref" => {}
                    _ if key.starts_with("x-") => {}
                    _ => {
                        let Some(method) = Method::parse(key).filter(|m| {
                            !key.bytes().any(|b| b.is_ascii_uppercase())
                                && (*m != Method::Query || self.kind == Kind::OpenApi32)
                        }) else {
                            self.defer(id, self.site(&value), Code::InvalidDeclaration)?;
                            continue;
                        };
                        if !conflicts.contains(method.as_str()) {
                            self.operation(
                                &mount,
                                item,
                                path_parameters.as_ref(),
                                method.as_str(),
                                &value,
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn operation(
        &mut self,
        mount: &Mount<'_>,
        item: &Value,
        path_parameters: Option<&Site>,
        token: &str,
        op: &Value,
    ) -> Result<(), Error> {
        if op.kind() != ValueKind::Object || op.get("$ref").is_some() {
            return self.defer(mount.declaration(), self.site(op), Code::InvalidDeclaration);
        }
        let nested = op.get("callbacks");
        match *mount {
            Mount::Path(path) => {
                if let Some(callbacks) = nested {
                    self.callbacks(
                        &callbacks,
                        Parent::Path {
                            path: path.into(),
                            method: token.into(),
                            site: self.site(op),
                        },
                    )?;
                }
            }
            Mount::Receiver(declaration, expression) => {
                let site = self.site(op);
                // Only ancestors of this use count. Two mounts of one operation
                // represent distinct provider consumption points.
                let mut cursor = declaration;
                while let Some(Parent::Receiver(parent)) = self.report.declarations[cursor].parent {
                    self.tick()?;
                    let previous = &self.report.methods[parent];
                    if previous.site == site {
                        return self.defer(Some(declaration), site, Code::ReferenceCycle);
                    }
                    cursor = previous.declaration;
                }
                let index = self.report.methods.len();
                if index >= self.operations {
                    return Err(Error::limited(
                        "description-limit",
                        "limits.operations",
                        "receiver methods",
                        self.operations,
                        index.saturating_add(1),
                    ));
                }
                let path_item = self.site(item);
                let operation_parameters = op.get("parameters").map(|v| self.site(&v));
                self.charge::<Receiver>(
                    path_item.pointer.len()
                        + path_parameters.map_or(0, |p| p.pointer.len())
                        + operation_parameters.as_ref().map_or(0, |p| p.pointer.len())
                        + site.pointer.len()
                        + token.len()
                        + expression.map_or(0, str::len),
                )?;
                self.report.methods.push(Receiver {
                    declaration,
                    expression: expression.map(str::to_owned),
                    path_item,
                    path_parameters: path_parameters.cloned(),
                    operation_parameters,
                    method: token.into(),
                    site,
                });
                if let Some(callbacks) = nested {
                    self.pending.push_back((index, callbacks));
                }
            }
        }
        Ok(())
    }
}
