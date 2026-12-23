//! Swagger 2.0 `readOnly`: a property whose Schema Object declares `readOnly: true` must not
//! be sent in a request body.
//!
//! The body's schema graph is read first, each authored site once however it is reached, so
//! a reference cycle ends. Only the sites from which such a property can be reached stay
//! live, and the body is read only where a live site applies: a member or item no live site
//! applies to is never visited, so a body reaching no `readOnly` property costs nothing per
//! element. Both readings share `limits.schema_fact_work` and check cancellation each step.
//!
//! A reference that does not resolve could declare anything of the instance it applies to,
//! so it is live too, and stands as that instance's `flag` wherever no `readOnly` site does:
//! a member it decides is reported as undecidable, never as `readOnly`.
//!
//! A `discriminator` selects, by the string its property holds in a body object, the
//! definition of that name when it inherits the discriminating schema through `allOf` and
//! references (Swagger 2.0 §6.4.18.2.1), so that model's declarations apply to the object too.
//! The definitions are read only once a discriminator is met, and the selection never leaves
//! the subtypes found then. Each discriminating property is read once per object, by name,
//! and its value finds the definition by name. A selected subtype that is itself `readOnly`
//! decides the property holding the object only when a schema that property's `properties`
//! entry applies selects it: through `additionalProperties` it declares no property, as such
//! a schema's own `readOnly` does not.
//!
//! A named definition that inherits the discriminating schema through no resolved schema, but
//! applies with a reference that does not resolve, may inherit it through that reference.
//! Each site's first such reference is found once for the whole graph, and only the definition
//! a value names is looked up: its reference is selected in its place, so it decides the
//! object as an unresolved reference applying there does, and never proves a `readOnly`.
//!
//! A pull reads the same graph for authoring notices ([`ReadOnly::discriminators`]) and
//! changes nothing a call reads.
use crate::stop::{Stop, denied, refused_because};
use crate::{Remedy, analysis, request};
use dynamic_openapi_client::{
    Cancellation, Document,
    diagnostics::Code,
    exact::{Value, ValueKind},
};
use openbindings::{JsonKind, JsonRef};
use openbindings_invocation::{CancellationToken, InvocationError};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

/// How one schema site applies with another.
#[derive(Clone, Copy, PartialEq)]
enum Edge {
    /// To the same instance: a reference's target, or a member of `allOf`.
    Same,
    /// To a member, by its name under `properties`.
    Property,
    /// To a member or item otherwise: `additionalProperties` or `items`.
    Other,
    /// To the same instance when its discriminator selects the subtype.
    Subtype,
}

struct Site {
    schema: Value,
    /// A Reference Object, which stands for its target alone: a `readOnly` beside `$ref`
    /// does not count.
    reference: bool,
    /// A Reference Object whose target is not found here.
    unresolved: bool,
    flagged: bool,
    same: Vec<usize>,
    /// The property a `discriminator` names.
    discriminator: Option<Rc<str>>,
    /// A member of the document's `definitions`.
    definition: bool,
    /// The definitions inheriting this site that its discriminator can select, ascending.
    subtypes: Vec<usize>,
}

/// What a schema applying at a body member declares of it.
pub(crate) enum Declared {
    /// A `readOnly` property, at this pointer.
    ReadOnly(String),
    /// Perhaps a `readOnly` property, or a member holding one: the reference at this pointer
    /// applies there and does not resolve.
    Unresolved(String),
}

/// One step from a container to the member or item the walk enters.
enum Token<'b> {
    Name(Cow<'b, str>),
    Index(usize),
}

/// What a pull reports of the discriminators a body schema reaches, in the order it reaches
/// them.
#[derive(Default)]
pub(crate) struct Discriminators {
    pub unlisted: Vec<Unlisted>,
    pub shared: Vec<Shared>,
}

/// A discriminating schema whose own `required` does not list its discriminator.
pub(crate) struct Unlisted {
    /// The schema's pointer within its own resource.
    pub at: String,
    /// Whether that resource is the entry document.
    pub entry: bool,
    /// The property the discriminator names.
    pub property: Rc<str>,
}

/// A name that the entry document and the resource declaring a discriminator both define,
/// each definition the discriminating schema or inheriting it.
pub(crate) struct Shared {
    pub name: String,
    /// The pointer of the entry document's definition, which a value of the name selects.
    pub entry: String,
    /// The pointer of the declaring resource's definition.
    pub other: String,
}

pub(crate) struct ReadOnly<'a> {
    document: &'a Document,
    control: &'a CancellationToken,
    cancellation: &'a Cancellation,
    work: usize,
    maximum: usize,
    sites: Vec<Site>,
    known: BTreeMap<(usize, usize), usize>,
    /// The document's `definitions`, once a discriminator is met.
    definitions: Option<Value>,
    /// Each edge as `(to, from, edge)`, sorted by `to` once the graph is read.
    edges: Vec<(usize, usize, Edge)>,
    /// For each site, a `readOnly` site, or failing one an unresolved reference, that applies
    /// with it to the same instance.
    flag: Vec<Option<usize>>,
    /// For each site, once a discriminator is met, an unresolved reference that applies with
    /// it to the same instance.
    open: Vec<Option<usize>>,
    /// Whether a definition has an `open` reference, so any discriminator may select one.
    unsure: bool,
    /// Whether a property with a `flag`, or an unresolved reference, can be reached from the
    /// site.
    live: Vec<bool>,
    seen: Vec<usize>,
    generation: usize,
}

fn container(value: &JsonRef<'_>) -> bool {
    value.native_octets().is_none() && matches!(value.kind(), JsonKind::Object | JsonKind::Array)
}

impl<'a> ReadOnly<'a> {
    pub fn new(
        document: &'a Document,
        control: &'a CancellationToken,
        cancellation: &'a Cancellation,
        work: usize,
    ) -> Self {
        Self {
            document,
            control,
            cancellation,
            work,
            maximum: work,
            sites: Vec::new(),
            known: BTreeMap::new(),
            definitions: None,
            edges: Vec::new(),
            flag: Vec::new(),
            open: Vec::new(),
            unsure: false,
            live: Vec::new(),
            seen: Vec::new(),
            generation: 0,
        }
    }

    /// The pointer within `body` of the first member it gives, `null` included, that a
    /// schema applying there declares a `readOnly` property, or that a reference applying
    /// there or to its container leaves undecided because it does not resolve here. Schemas
    /// apply through `properties`, schema-valued `additionalProperties`, `items`, `allOf`,
    /// references and the subtype a `discriminator` selects. No other assertion is checked.
    pub fn member(
        &mut self,
        body: JsonRef<'_>,
        schema: &Value,
    ) -> Result<Option<(String, Declared)>, Stop> {
        if !container(&body) {
            return Ok(None);
        }
        let Some(root) = self.read(schema)? else {
            return Ok(None);
        };
        self.mark();
        if !self.live[root] {
            return Ok(None);
        }
        // Each entered member or item, with the trail entry of its container, so a pointer
        // is written only for a refusal, and the live sites its `properties` entries apply.
        let mut trail: Vec<(Option<usize>, Token<'_>)> = Vec::new();
        let mut pending = vec![(None, body, self.applied(vec![root])?, Vec::new())];
        while let Some((at, value, (applied, selects), naming)) = pending.pop() {
            let mut children = Vec::new();
            if value.kind() == JsonKind::Object {
                let (applied, flag) = self.select(&value, applied, selects, &naming)?;
                // A subtype a naming schema selects that is itself `readOnly`, or does not
                // resolve, decides the property holding the object.
                if let (Some(flag), Some(entry)) = (flag, at)
                    && let (parent, Token::Name(name)) = &trail[entry]
                {
                    let at = pointer(&trail, *parent, name);
                    let site = self.sites[flag].schema.location().pointer;
                    return Ok(Some(if self.sites[flag].flagged {
                        (at, Declared::ReadOnly(site))
                    } else {
                        (at, Declared::Unresolved(site))
                    }));
                }
                for member in value.members().into_iter().flatten() {
                    let Some(name) = member.name.as_str() else {
                        continue;
                    };
                    self.step(applied.len())?;
                    let mut below = Vec::new();
                    let mut named = Vec::new();
                    // An unresolved reference deciding the member, reported only if no
                    // schema applying there proves it `readOnly`.
                    let mut undecided = None;
                    for &site in applied.iter() {
                        if self.sites[site].unresolved {
                            undecided = undecided.or(Some(site));
                            continue;
                        }
                        let schema = &self.sites[site].schema;
                        let child = match schema.get("properties").and_then(|p| p.get(&name)) {
                            Some(property) => {
                                let property = self.find(&property);
                                match property.and_then(|p| self.flag[p]) {
                                    Some(flag) if self.sites[flag].flagged => {
                                        let declared = self.sites[flag].schema.location().pointer;
                                        let at = pointer(&trail, at, &name);
                                        return Ok(Some((at, Declared::ReadOnly(declared))));
                                    }
                                    Some(flag) => undecided = undecided.or(Some(flag)),
                                    None => {}
                                }
                                named.extend(property.filter(|&p| self.live[p]));
                                property
                            }
                            None => schema
                                .get("additionalProperties")
                                .and_then(|a| self.find(&a)),
                        };
                        below.extend(child.filter(|&child| self.live[child]));
                    }
                    if let Some(site) = undecided {
                        let reference = self.sites[site].schema.location().pointer;
                        let at = pointer(&trail, at, &name);
                        return Ok(Some((at, Declared::Unresolved(reference))));
                    }
                    if !below.is_empty() && container(&member.value) {
                        trail.push((at, Token::Name(name)));
                        let below = self.applied(below)?;
                        children.push((Some(trail.len() - 1), member.value, below, named));
                    }
                }
            } else {
                // An unresolved reference may declare the items, so it applies to them too.
                // An `items` list gives each position its own schema, and an item past its
                // end none (OA20-021).
                let mut every = Vec::new();
                let mut placed: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                for &site in applied.iter() {
                    if self.sites[site].unresolved {
                        every.push(site);
                        continue;
                    }
                    let Some(items) = self.sites[site].schema.get("items") else {
                        continue;
                    };
                    let Some(list) = items.elements() else {
                        every.extend(self.find(&items).filter(|&items| self.live[items]));
                        continue;
                    };
                    for (index, schema) in list.enumerate() {
                        self.step(1)?;
                        if let Some(schema) = self.find(&schema).filter(|&s| self.live[s]) {
                            placed.entry(index).or_default().push(schema);
                        }
                    }
                }
                if every.is_empty() && placed.is_empty() {
                    continue;
                }
                let shared = self.applied(every.clone())?;
                for (index, item) in value.elements().into_iter().flatten().enumerate() {
                    self.step(1)?;
                    if !container(&item) {
                        continue;
                    }
                    let below = match placed.remove(&index) {
                        Some(mut placed) => {
                            placed.extend(&every);
                            self.applied(placed)?
                        }
                        None if every.is_empty() => continue,
                        None => shared.clone(),
                    };
                    trail.push((at, Token::Index(index)));
                    children.push((Some(trail.len() - 1), item, below, Vec::new()));
                }
            }
            pending.extend(children.into_iter().rev());
        }
        Ok(None)
    }

    /// Read every site the root reaches, once each, with its edges. `None` when the root is
    /// no schema.
    fn read(&mut self, root: &Value) -> Result<Option<usize>, Stop> {
        let root = self.site(root)?;
        let mut named = false;
        let mut at = 0;
        loop {
            self.scan(at)?;
            at = self.sites.len();
            // A discriminator selects among the document's named definitions, so once one is
            // met each definition is read too, to find those inheriting it.
            if named || self.sites.iter().all(|site| site.discriminator.is_none()) {
                break;
            }
            named = true;
            let definitions = self.document.root().get("definitions");
            let members = definitions
                .iter()
                .flat_map(|d| d.members().into_iter().flatten());
            for (_, schema) in members {
                if let Some(site) = self.site(&schema)? {
                    self.sites[site].definition = true;
                }
            }
            self.definitions = definitions;
        }
        if named {
            self.subtypes()?;
        }
        Ok(root)
    }

    /// Read the edges of each site from `at` on, the sites they add included.
    fn scan(&mut self, mut at: usize) -> Result<(), Stop> {
        while at < self.sites.len() {
            let schema = self.sites[at].schema.clone();
            if schema.get("$ref").is_some() {
                self.sites[at].reference = true;
                let target = self.target(&schema)?;
                match target.or_else(|| self.listed_target(&schema)) {
                    Some(target) => self.edge(at, &target, Edge::Same)?,
                    None => self.sites[at].unresolved = true,
                }
            } else {
                self.sites[at].flagged =
                    schema.get("readOnly").and_then(|v| v.as_bool()) == Some(true);
                self.sites[at].discriminator = schema
                    .get("discriminator")
                    .and_then(|d| d.as_str().map(Rc::from));
                let all = schema.get("allOf");
                for member in all.iter().flat_map(|a| a.elements().into_iter().flatten()) {
                    self.edge(at, &member, Edge::Same)?;
                }
                let properties = schema.get("properties");
                let properties = properties
                    .iter()
                    .flat_map(|p| p.members().into_iter().flatten());
                for (_, property) in properties {
                    self.edge(at, &property, Edge::Property)?;
                }
                let items = schema.get("items");
                let list = items.as_ref().and_then(|items| items.elements());
                for item in list.into_iter().flatten() {
                    self.edge(at, &item, Edge::Other)?;
                }
                for child in [schema.get("additionalProperties"), items]
                    .into_iter()
                    .flatten()
                {
                    self.edge(at, &child, Edge::Other)?;
                }
            }
            at += 1;
        }
        Ok(())
    }

    /// The client's graph holds no schema inside an `items` list, so a reference there is
    /// followed here, within its own file only: the client loads no other file for it.
    fn listed_target(&self, reference: &Value) -> Option<Value> {
        let id = reference.source_context().id;
        let mut resources = self.document.resources();
        let resource = resources.find(|r| r.root().source_context().id == id)?;
        let indexed = resource.schema_at(&reference.location().pointer);
        if !matches!(indexed, Err(e) if e.code() == Code::WrongReferenceKind) {
            return None;
        }
        let spelling = reference.get("$ref")?;
        let spelling = spelling.as_str().filter(|s| s.starts_with('#'))?;
        let uri = fluent_uri::UriRef::parse(spelling).ok()?;
        let pointer = uri.fragment()?.decode().to_string().ok()?;
        let target = resource.root().pointer(&pointer).ok()?;
        (target.kind() == ValueKind::Object).then_some(target)
    }

    /// The discriminators the body schema reaches through every edge, selected subtypes
    /// included, that their own schema's `required` does not list, and each name that the
    /// entry document and the resource declaring a reached discriminator both define, where
    /// the entry document's definition inherits the discriminating schema and that
    /// resource's definition is it or inherits it. Only the declaring resources' definitions
    /// of names the entry document also defines are read, and every step, each resource and
    /// pointer written included, counts against the same budget.
    pub(crate) fn discriminators(&mut self, schema: &Value) -> Result<Discriminators, Stop> {
        let mut found = Discriminators::default();
        let Some(root) = self.read(schema)? else {
            return Ok(found);
        };
        if self.sites.iter().all(|site| site.discriminator.is_none()) {
            return Ok(found);
        }
        self.step(self.edges.len())?;
        let mut forward: Vec<(usize, usize)> = (self.edges.iter())
            .map(|&(to, from, _)| (from, to))
            .collect();
        forward.sort_unstable();
        self.generation += 1;
        let mut bases = Vec::new();
        let mut pending = vec![root];
        while let Some(at) = pending.pop() {
            if std::mem::replace(&mut self.seen[at], self.generation) == self.generation {
                continue;
            }
            if self.sites[at].discriminator.is_some() {
                bases.push(at);
            }
            let start = forward.partition_point(|&(from, _)| from < at);
            let end = forward.partition_point(|&(from, _)| from <= at);
            self.step(1 + end - start)?;
            pending.extend(forward[start..end].iter().map(|&(_, to)| to));
        }
        bases.sort_unstable();
        let entry = self.document.root().source_context().id;
        let mut declaring = BTreeSet::new();
        for &base in &bases {
            let schema = self.sites[base].schema.clone();
            let id = schema.source_context().id;
            if id != entry {
                declaring.insert(id);
            }
            let property = self.sites[base]
                .discriminator
                .clone()
                .expect("a discriminator");
            let mut required = false;
            let names = schema.get("required");
            for name in names
                .iter()
                .flat_map(|n| n.elements().into_iter().flatten())
            {
                self.step(1)?;
                if name.as_str() == Some(&*property) {
                    required = true;
                    break;
                }
            }
            if !required {
                let at = schema.location().pointer;
                self.step(at.len() + property.len())?;
                found.unlisted.push(Unlisted {
                    at,
                    entry: id == entry,
                    property,
                });
            }
        }
        let Some(definitions) = self.definitions.clone().filter(|_| !declaring.is_empty()) else {
            return Ok(found);
        };
        let mut named = BTreeMap::new();
        for (name, definition) in definitions.members().into_iter().flatten() {
            self.step(1)?;
            if let Some(site) = self.find(&definition) {
                named.insert(name, site);
            }
        }
        // Each declaring resource's definitions of those names, with the entry document's
        // definition of the same name.
        let start = self.sites.len();
        let mut others = BTreeMap::new();
        let document = self.document;
        for resource in document.resources() {
            self.step(1)?;
            let resource = resource.root();
            if !declaring.contains(&resource.source_context().id) {
                continue;
            }
            let members = resource.get("definitions");
            let members = members
                .iter()
                .flat_map(|d| d.members().into_iter().flatten());
            for (name, definition) in members {
                self.step(1)?;
                if let Some(&selected) = named.get(name)
                    && let Some(other) = self.site(&definition)?
                {
                    others.insert(other, (name.to_owned(), selected));
                }
            }
        }
        if others.is_empty() {
            return Ok(found);
        }
        self.scan(start)?;
        self.step(self.edges.len())?;
        self.edges.sort_unstable_by_key(|&(to, ..)| to);
        let mut reported = BTreeSet::new();
        for base in bases {
            let site = &self.sites[base];
            let id = site.schema.source_context().id;
            if site.subtypes.is_empty() || id == entry {
                continue;
            }
            // Only a definition of the resource declaring this discriminator.
            let wanted = |site: &Site, at: usize| {
                others.contains_key(&at) && site.schema.source_context().id == id
            };
            for other in self.inheriting(base, wanted)? {
                let (name, selected) = &others[&other];
                // Two definitions whose references reach one schema define it once.
                if reported.contains(name.as_str())
                    || self.sites[base].subtypes.binary_search(selected).is_err()
                    || self.resolved(*selected)? == self.resolved(other)?
                {
                    continue;
                }
                let entry_at = self.sites[*selected].schema.location().pointer;
                let other_at = self.sites[other].schema.location().pointer;
                self.step(name.len() + entry_at.len() + other_at.len())?;
                reported.insert(name.as_str());
                found.shared.push(Shared {
                    name: name.clone(),
                    entry: entry_at,
                    other: other_at,
                });
            }
        }
        Ok(found)
    }

    /// The site a chain of resolved references from `at` ends at, `at` itself for any other.
    fn resolved(&mut self, mut at: usize) -> Result<usize, Stop> {
        for _ in 0..self.sites.len() {
            let site = &self.sites[at];
            let Some(&target) = site.same.first().filter(|_| site.reference) else {
                break;
            };
            at = target;
            self.step(1)?;
        }
        Ok(at)
    }

    /// Give each discriminating site the definitions other than itself that apply with it to
    /// the same instance ([`Self::inheriting`]), and an edge from each.
    fn subtypes(&mut self) -> Result<(), Stop> {
        self.edges.sort_unstable_by_key(|&(to, ..)| to);
        let mut found = Vec::new();
        for base in 0..self.sites.len() {
            if self.sites[base].discriminator.is_none() {
                continue;
            }
            let subtypes = self.inheriting(base, |site, at| at != base && site.definition)?;
            found.extend(
                subtypes
                    .iter()
                    .map(|&subtype| (subtype, base, Edge::Subtype)),
            );
            self.sites[base].subtypes = subtypes;
        }
        self.edges.extend(found);
        Ok(())
    }

    /// The sites `wanted` keeps among `base` and those applying it to their instance, found
    /// by following `Same` edges backwards from it, ascending. The edges are sorted by their
    /// target.
    fn inheriting(
        &mut self,
        base: usize,
        wanted: impl Fn(&Site, usize) -> bool,
    ) -> Result<Vec<usize>, Stop> {
        self.generation += 1;
        let mut found = Vec::new();
        let mut pending = vec![base];
        while let Some(to) = pending.pop() {
            if std::mem::replace(&mut self.seen[to], self.generation) == self.generation {
                continue;
            }
            if wanted(&self.sites[to], to) {
                found.push(to);
            }
            self.step(1 + sources(&self.edges, to).len())?;
            let same = sources(&self.edges, to)
                .iter()
                .filter(|&&(.., e)| e == Edge::Same);
            pending.extend(same.map(|&(_, from, _)| from));
        }
        found.sort_unstable();
        Ok(found)
    }

    /// The site of an object schema, added when first seen, after one step.
    fn site(&mut self, schema: &Value) -> Result<Option<usize>, Stop> {
        self.step(1)?;
        if schema.kind() != ValueKind::Object {
            return Ok(None);
        }
        let next = self.sites.len();
        let at = *self.known.entry(identity(schema)).or_insert(next);
        if at == next {
            self.sites.push(Site {
                schema: schema.clone(),
                reference: false,
                unresolved: false,
                flagged: false,
                same: Vec::new(),
                discriminator: None,
                definition: false,
                subtypes: Vec::new(),
            });
            self.flag.push(None);
            self.open.push(None);
            self.live.push(false);
            self.seen.push(0);
        }
        Ok(Some(at))
    }

    fn edge(&mut self, from: usize, to: &Value, edge: Edge) -> Result<(), Stop> {
        if let Some(to) = self.site(to)? {
            if edge == Edge::Same {
                self.sites[from].same.push(to);
            }
            self.edges.push((to, from, edge));
        }
        Ok(())
    }

    /// The site of a schema the graph holds.
    fn find(&self, schema: &Value) -> Option<usize> {
        if schema.kind() != ValueKind::Object {
            return None;
        }
        self.known.get(&identity(schema)).copied()
    }

    /// Set `flag`, `open` and `live` by following edges backwards, each edge at most once per flag
    /// kind, once for `open` and once for `live`. `readOnly` sites flag first, so an
    /// unresolved reference flags only the sites no `readOnly` one does.
    fn mark(&mut self) {
        self.edges.sort_unstable_by_key(|&(to, ..)| to);
        for proven in [true, false] {
            let mut pending = Vec::new();
            for (at, site) in self.sites.iter().enumerate() {
                if (site.flagged && proven) || (site.unresolved && !proven) {
                    self.flag[at] = Some(at);
                    pending.push(at);
                }
            }
            spread(&self.edges, &mut self.flag, pending);
        }
        if self.definitions.is_some() {
            let unresolved: Vec<usize> = (0..self.sites.len())
                .filter(|&at| self.sites[at].unresolved)
                .collect();
            for &at in &unresolved {
                self.open[at] = Some(at);
            }
            spread(&self.edges, &mut self.open, unresolved);
            self.unsure = (self.sites.iter().zip(&self.open))
                .any(|(site, open)| site.definition && open.is_some());
        }
        // A subtype with a `flag` can decide the property holding its instance, as a property
        // with one does.
        let mut pending: Vec<usize> = (self.edges.iter())
            .filter(|&&(to, _, edge)| {
                matches!(edge, Edge::Property | Edge::Subtype) && self.flag[to].is_some()
            })
            .map(|&(_, from, _)| from)
            .collect();
        pending.extend((0..self.sites.len()).filter(|&at| self.sites[at].unresolved));
        // A discriminator may then select a definition by its unresolved reference.
        if self.unsure {
            pending
                .extend((0..self.sites.len()).filter(|&at| self.sites[at].discriminator.is_some()));
        }
        while let Some(at) = pending.pop() {
            if !std::mem::replace(&mut self.live[at], true) {
                pending.extend(sources(&self.edges, at).iter().map(|&(_, from, _)| from));
            }
        }
    }

    /// The live sites other than resolved references that apply with the live sites
    /// `pending`, and whether a discriminator among them can select a subtype.
    fn applied(&mut self, pending: Vec<usize>) -> Result<(Rc<[usize]>, bool), Stop> {
        self.generation += 1;
        let mut applied = Vec::new();
        self.close(pending, &mut applied)?;
        let selects = applied.iter().any(|&at| self.selecting(at));
        Ok((applied.into(), selects))
    }

    /// Whether a discriminator at the site can select a subtype, or a definition by its
    /// unresolved reference.
    fn selecting(&self, at: usize) -> bool {
        let site = &self.sites[at];
        site.discriminator.is_some() && (self.unsure || !site.subtypes.is_empty())
    }

    /// Add to `into` the live sites other than resolved references that apply with the live
    /// sites `pending` and are not yet seen in this generation. A site that is not live
    /// reaches none that is, so only live ones are followed.
    fn close(&mut self, mut pending: Vec<usize>, into: &mut Vec<usize>) -> Result<(), Stop> {
        while let Some(at) = pending.pop() {
            self.step(1)?;
            if std::mem::replace(&mut self.seen[at], self.generation) == self.generation {
                continue;
            }
            let site = &self.sites[at];
            if !site.reference || site.unresolved {
                into.push(at);
            }
            pending.extend(site.same.iter().filter(|&&to| self.live[to]));
        }
        Ok(())
    }

    /// `applied` with the live subtypes the object's discriminator values select, and theirs
    /// in turn, each site read once, and the `flag` of a subtype selected by a site that the
    /// `properties` entries naming the object, `naming`, apply, a `readOnly` one first.
    fn select(
        &mut self,
        object: &JsonRef<'_>,
        applied: Rc<[usize]>,
        selects: bool,
        naming: &[usize],
    ) -> Result<(Rc<[usize]>, Option<usize>), Stop> {
        if !selects {
            return Ok((applied, None));
        }
        self.generation += 1;
        let mut sites = Vec::new();
        let mut values = BTreeMap::new();
        let mut flag: Option<usize> = None;
        let mut next = 0;
        // What the naming sites reach first, then the rest, which decides no property.
        for (seeds, decides) in [(naming.to_vec(), true), (applied.to_vec(), false)] {
            self.close(seeds, &mut sites)?;
            while let Some(&at) = sites.get(next) {
                next += 1;
                let Some(subtype) = self.subtype(object, at, &mut values)? else {
                    continue;
                };
                if decides
                    && let Some(found) = self.flag[subtype]
                    && flag.is_none_or(|flag| !self.sites[flag].flagged)
                {
                    flag = Some(found);
                }
                if self.live[subtype] {
                    self.close(vec![subtype], &mut sites)?;
                }
            }
        }
        Ok((sites.into(), flag))
    }

    /// The subtype of `at` that the object's discriminator value names, after one step. Each
    /// property's value is read once per object, in `values`, and finds its definition by
    /// name. A value naming the site itself, or a definition inheriting it through no resolved
    /// schema and applying with no unresolved reference, selects nothing; one applying with
    /// such a reference selects that reference, which proves no `readOnly`.
    fn subtype(
        &mut self,
        object: &JsonRef<'_>,
        at: usize,
        values: &mut BTreeMap<Rc<str>, Option<usize>>,
    ) -> Result<Option<usize>, Stop> {
        let Some(property) = self.sites[at]
            .discriminator
            .clone()
            .filter(|_| self.selecting(at))
        else {
            return Ok(None);
        };
        self.step(1)?;
        let named = match values.get(&*property) {
            Some(&named) => named,
            None => {
                let value = object.get(&property);
                let named = value
                    .filter(|v| v.kind() == JsonKind::String)
                    .and_then(|v| {
                        let definition = self.definitions.as_ref()?.get(&v.as_str()?)?;
                        self.find(&definition)
                    });
                values.insert(property, named);
                named
            }
        };
        Ok(named.and_then(
            |named| match self.sites[at].subtypes.binary_search(&named) {
                Ok(_) => Some(named),
                Err(_) if named != at => self.open[named],
                Err(_) => None,
            },
        ))
    }

    /// The schema a Reference Object reaches in the client's graph, `None` when it does not
    /// resolve here.
    fn target(&self, reference: &Value) -> Result<Option<Value>, Stop> {
        let id = reference.source_context().id;
        let Some(handle) = self
            .document
            .resources()
            .find(|r| r.root().source_context().id == id)
            .and_then(|r| r.schema_at(&reference.location().pointer).ok())
        else {
            return Ok(None);
        };
        let Some(edge) = handle.references().ok().and_then(|mut edges| {
            edges.find(|e| e.kind() == dynamic_openapi_client::schema::SchemaReferenceKind::Ref)
        }) else {
            return Ok(None);
        };
        match edge.resolve_static_with_cancellation(self.cancellation) {
            Ok(resolved) => Ok(Some(resolved.target().authored())),
            Err(diagnostic) => match analysis::stopped(&diagnostic, "description-limit") {
                Some(error) => Err(denied(&error, self.control)),
                None => Ok(None),
            },
        }
    }

    fn step(&mut self, steps: usize) -> Result<(), Stop> {
        if self.control.is_cancelled() {
            return Err(InvocationError::cancelled().into());
        }
        let maximum = self.maximum;
        self.work = self.work.checked_sub(steps).ok_or_else(|| {
            refused_because(
                "description-limit",
                message!(
                    "Checking the body for readOnly properties takes more than limits.schema_fact_work, {} steps.",
                    maximum
                ),
                Remedy::implementation_limit("limits.schema_fact_work"),
            )
        })?;
        Ok(())
    }
}

/// A schema's authored site: its source and the offset where it starts in that source's
/// indexed text, read from the slices themselves so no pointer is written.
fn identity(schema: &Value) -> (usize, usize) {
    let start = schema.raw().as_ptr() as usize - schema.source().as_ptr() as usize;
    (schema.source_context().id, start)
}

/// The edges into `to`, of edges sorted by their target.
fn sources(edges: &[(usize, usize, Edge)], to: usize) -> &[(usize, usize, Edge)] {
    let start = edges.partition_point(|&(at, ..)| at < to);
    let end = edges.partition_point(|&(at, ..)| at <= to);
    &edges[start..end]
}

/// Give each site that applies through `Same` edges with a marked one, and has no mark, the
/// mark of a site it reaches, from the marked sites `pending`, each site marked once.
fn spread(edges: &[(usize, usize, Edge)], marks: &mut [Option<usize>], mut pending: Vec<usize>) {
    while let Some(to) = pending.pop() {
        for &(_, from, edge) in sources(edges, to) {
            if edge == Edge::Same && marks[from].is_none() {
                marks[from] = marks[to];
                pending.push(from);
            }
        }
    }
}

/// The pointer to the member `name` of the container `at` enters.
fn pointer(trail: &[(Option<usize>, Token<'_>)], mut at: Option<usize>, name: &str) -> String {
    let mut tokens = vec![request::pointer_token(name)];
    while let Some(entry) = at {
        let (parent, token) = &trail[entry];
        tokens.push(match token {
            Token::Name(name) => request::pointer_token(name),
            Token::Index(index) => index.to_string(),
        });
        at = *parent;
    }
    tokens
        .iter()
        .rev()
        .map(|token| format!("/{token}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Options};
    use serde_json_compat::json;

    #[test]
    fn a_cancelled_resolution_ends_the_walk_as_cancelled() {
        let to = |name: &str| json!({"$ref": format!("#/definitions/{name}")});
        let api = json!({
            "swagger": "2.0",
            "info": {"title": "ReadOnly", "version": "1"},
            "host": "fields.example.test",
            "schemes": ["https"],
            "consumes": ["application/json"],
            "definitions": {
                "Item": {"type": "object", "properties": {
                    "id": {"type": "integer", "readOnly": true}
                }},
                "Alias": to("Item")
            },
            "paths": {"/items": {"post": {
                "parameters": [
                    {"in": "body", "name": "body", "required": true, "schema": to("Alias")}
                ],
                "responses": {"204": {"description": "ok"}}
            }}}
        });
        let data = crate::json(&json!({"document": api.to_string()})).unwrap();
        let never = std::sync::atomic::AtomicBool::new(false);
        let live = Cancellation::default();
        let prepared =
            analysis::prepare(Kind::Swagger20, &data, &Options::default(), &never, &live).unwrap();
        let reference = (prepared.document.root().get("definitions"))
            .and_then(|definitions| definitions.get("Alias"))
            .unwrap();
        let control = CancellationToken::new();
        let walk = ReadOnly::new(&prepared.document, &control, &live, usize::MAX);
        assert!(matches!(walk.target(&reference), Ok(Some(_))));
        // Client cancellation is not an unresolved reference.
        let cancelled = Cancellation::default();
        cancelled.cancel();
        let walk = ReadOnly::new(&prepared.document, &control, &cancelled, usize::MAX);
        let Err(Stop::Ended(error)) = walk.target(&reference) else {
            panic!("a cancelled resolution ends the walk");
        };
        assert_eq!(error.code(), InvocationError::cancelled().code());
    }
}
