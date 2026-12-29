//! Check the contracts that can change behind a reference before offering edits.
use super::*;
use openbindings::{ReferenceLimits, ReferenceReport, ReferenceResolution};

impl Pull<'_> {
    /// A proposal changes the operation slot, which can also realize a different
    /// binding. Preserve the slot if a single write cannot satisfy both targets.
    pub(super) fn guard_binding_edits(&mut self) -> Result<(), Error> {
        if !self.round.edits_slots {
            return Ok(());
        }
        let mut bindings = BTreeMap::<_, Vec<_>>::new();
        for binding in self.interface.bindings().into_iter().flatten() {
            bindings
                .entry(binding.operation_key().into_owned())
                .or_default()
                .push(binding);
        }
        let inventory = self.reference_report();
        // Each operation a place outside it refers to, with the first such place.
        let mut referred = BTreeMap::new();
        if let ReferenceReport::Complete { references } = inventory {
            for reference in references {
                check(self.control)?;
                if let ReferenceResolution::Located { target, .. } = &reference.resolution
                    && let Some(operation) = target.pointer.as_str().and_then(operation_name)
                    && let Some(place) = reference.location.pointer.as_str()
                    && operation_name(place) != Some(operation)
                {
                    referred.entry(operation).or_insert(contract_pointer(place));
                }
            }
        }
        let mut blocked = BTreeMap::new();
        let mut checked = BTreeSet::new();
        for entry in self
            .round
            .existing
            .iter()
            .filter(|row| row.contains(r#""proposal":"#))
        {
            check(self.control)?;
            let row = JsonValue::parse_with_limits(entry, crate::admitted_json_limits())
                .map_err(limit)?;
            let (Some(binding), Some(proposal)) =
                (self.binding_in(row.view()), row.get("proposal"))
            else {
                continue;
            };
            let operation = binding.operation_key();
            let peers = &bindings[&*operation];
            for (index, side) in ["input", "output"].into_iter().enumerate() {
                let value = proposal.get(side);
                if value.is_none() && !removes(proposal, side) {
                    continue;
                }
                if !referred.contains_key(crate::request::pointer_token(&operation).as_str())
                    && peers.len() > 1
                {
                    let old = self
                        .original
                        .document()
                        .at(&operation_slot(&operation, index == 1));
                    let mut named = false;
                    renames::walk_refs(old.into_iter().chain(value), self.control, |_, _| {
                        named = true
                    })?;
                    if !named {
                        continue;
                    }
                }
                if !checked.insert((
                    operation.to_string(),
                    index,
                    value.map(|schema| schema.text().into_owned()),
                )) {
                    continue;
                }
                let place = referred
                    .get(crate::request::pointer_token(&operation).as_str())
                    .map(|place| place.to_string());
                if place.is_some()
                    || matches!(inventory, ReferenceReport::Incomplete { .. })
                    || peers.len() > 1
                        && peers.iter().any(|peer| {
                            self.round.expected.get(peer.key()).is_none_or(|parts| {
                                let expected = parts[index].as_ref();
                                // Members the peer's map does not take are none of its own.
                                let taken = self.round.taken.get(peer.key());
                                let part = value.zip(taken.filter(|_| index == 0));
                                let part = part
                                    .and_then(|(value, taken)| through::only(value, taken))
                                    .and_then(|(text, _)| through::parsed(text).ok());
                                let value = part.as_ref().map(JsonValue::view).or(value);
                                if value.map(|schema| schema.text())
                                    == expected.map(JsonValue::text)
                                {
                                    return false;
                                }
                                let expected = expected
                                    .map(|schema| self.offered_context.schema(schema.clone()));
                                let proposed = value
                                    .map(|schema| self.offered_context.schema(schema.to_owned()));
                                self.compare(proposed.as_ref(), expected.as_ref()).0
                                    != Verdict::Same
                            })
                        })
                {
                    blocked.insert(operation.to_string(), place);
                }
            }
        }
        if blocked.is_empty() {
            return Ok(());
        }
        for at in 0..self.round.existing.len() {
            let row = self.round.existing[at].as_str();
            let value =
                JsonValue::parse_with_limits(row, crate::admitted_json_limits()).map_err(limit)?;
            let Some(binding) = value
                .get("binding")
                .and_then(JsonRef::as_str)
                .and_then(|key| self.interface.binding(&key))
            else {
                continue;
            };
            let operation = binding.operation_key();
            let Some(place) = blocked.get(&*operation) else {
                continue;
            };
            self.round.expected.remove(binding.key());
            let changed = value.get("message").and_then(JsonRef::as_str);
            let shared = if let Some(place) = place {
                let place = crate::needs::quoted_pointer(place);
                format!("also changes {place}, which refers to it. Give that place its own schema.")
            } else {
                let mut peers = bindings[&*operation].iter();
                let peer = peers.find(|peer| peer.key() != binding.key());
                let peer = peer.map_or("another contract".into(), |peer| {
                    format!("binding {}", crate::stop::quoted(peer.key()))
                });
                format!(
                    "may break {peer}, which shares it. Give the dependent bindings their own operations."
                )
            };
            let own = || format!("/operations/{}", crate::request::pointer_token(&operation));
            let mut guarded = unassessed(
                "operation-contract-shared",
                &format!(
                    "{} Changing this operation's schema {shared}",
                    changed
                        .as_deref()
                        .unwrap_or("Another binding changes this operation.")
                ),
                &Remedy::obi_document(place.clone().unwrap_or_else(own)).stated(),
            );
            guarded.insert("binding", J::str(binding.key()));
            if let Some(notices) = value.get("notices") {
                guarded.insert("notices", J::Raw(notices.text().into_owned()));
            }
            self.round.report += row.len();
            self.round.existing[at] = self.charge(guarded)?;
        }
        Ok(())
    }

    fn binding_in(&self, row: JsonRef<'_>) -> Option<openbindings::Binding> {
        self.interface.binding(&row.get("binding")?.as_str()?)
    }

    fn reference_report(&self) -> &ReferenceReport {
        self.references.get_or_init(|| {
            let mut limits = ReferenceLimits::default();
            // The document is already admitted. A separate report-text limit
            // must not change which of its existing schemas can keep a name.
            limits.max_report_bytes = usize::MAX;
            self.interface
                .document()
                .references_with_resources_and_limits(Default::default(), limits, self.control)
        })
    }

    /// A tighter predicate under one negation or a zero-match limit admits more
    /// inputs. Keep this proof local to leaves and to paths whose use we know.
    /// Visit each held contract at most once per kind of use. A positive or
    /// unknown use of the same name prevents discarding its breaking judgment.
    pub(super) fn reversed_input_leaves(&self) -> Result<BTreeSet<String>, Error> {
        let ReferenceReport::Complete { references } = self.reference_report() else {
            check(self.control)?;
            return Ok(BTreeSet::new());
        };
        let mut links = BTreeMap::<_, Vec<_>>::new();
        let mut pending = Vec::new();
        let document = self.interface.document().value();
        for reference in references {
            check(self.control)?;
            let ReferenceResolution::Located {
                target,
                dynamic_lookup: false,
            } = &reference.resolution
            else {
                return Ok(BTreeSet::new());
            };
            let (Some(site), Some(to)) =
                (reference.location.pointer.as_str(), target.pointer.as_str())
            else {
                return Ok(BTreeSet::new());
            };
            if reference.resource_root.is_some()
                || target.retrieval_uri.is_some()
                || !to.starts_with("/schemas/")
                || contract_pointer(to) != to
            {
                return Ok(BTreeSet::new());
            }
            let parent = contract_pointer(site);
            let reversed = document
                .at(parent)
                .and_then(|schema| reverses(schema, &site[parent.len()..]));
            if parent.starts_with("/schemas/") {
                links.entry(parent).or_default().push((to, reversed));
            } else {
                let input = parent.starts_with("/operations/") && parent.ends_with("/input");
                pending.push((to, if input { reversed } else { None }));
            }
        }
        let mut seen = BTreeSet::new();
        while let Some((name, usage)) = pending.pop() {
            check(self.control)?;
            if seen.insert((name, usage))
                && let Some(edges) = links.get(name)
            {
                for &(target, flip) in edges {
                    pending.push((target, usage.zip(flip).map(|(a, b)| a ^ b)));
                }
            }
        }
        Ok(seen
            .iter()
            .filter(|&&(name, usage)| {
                usage == Some(true)
                    && !links.contains_key(name)
                    && !seen.contains(&(name, None))
                    && !seen.contains(&(name, Some(false)))
            })
            .map(|&(name, _)| name.to_owned())
            .collect())
    }

    pub(super) fn schema_name_conflicts(
        &mut self,
        schemas: &[SchemaEntry],
        matched: &[(openbindings::Binding, targets::Bound)],
        unmatched: &[(openbindings::Binding, targets::Bound)],
        variants: &BTreeMap<String, usize>,
        affected_operations: &mut BTreeSet<String>,
    ) -> Result<BTreeMap<String, String>, Error> {
        let changes: BTreeMap<_, _> = schemas
            .iter()
            .filter(|(_, _, row)| row["status"] != J::str("current"))
            .map(|(from, to, row)| (to.as_str(), (from, row)))
            .collect();
        if changes.is_empty() {
            return Ok(BTreeMap::new());
        }
        let ReferenceReport::Complete { references } = self.reference_report() else {
            check(self.control)?;
            return Ok(changes
                .into_iter()
                .filter(|(_, (_, row))| row.contains_key("proposal"))
                .map(|(to, (from, _))| (to.to_owned(), from.clone()))
                .collect());
        };
        let mut links = BTreeMap::<_, Vec<_>>::new();
        for reference in references {
            check(self.control)?;
            if let ReferenceResolution::Located {
                target,
                dynamic_lookup,
            } = &reference.resolution
            {
                let site = reference.location.pointer.to_string();
                let target = target.pointer.to_string();
                links
                    .entry(contract_pointer(&site).to_owned())
                    .or_default()
                    .push(if *dynamic_lookup {
                        String::new()
                    } else {
                        contract_pointer(&target).to_owned()
                    });
            }
        }
        let targets: BTreeMap<_, _> = matched
            .iter()
            .filter_map(|(binding, target)| {
                let targets::Bound::Target(index, _) = target else {
                    return None;
                };
                Some((binding.key(), *variants.get(binding.key()).unwrap_or(index)))
            })
            .collect();
        let mut unassessed = BTreeSet::new();
        for row in self
            .round
            .existing
            .iter()
            .filter(|row| row.contains(r#""status":"unassessed""#))
        {
            let value = JsonValue::parse_with_limits(row.as_str(), crate::admitted_json_limits())
                .map_err(limit)?;
            unassessed.extend(
                value
                    .get("binding")
                    .and_then(JsonRef::as_str)
                    .map(Cow::into_owned),
            );
        }
        // The source has no operation left for these bindings, so it has no contract
        // for them that a schema edit could contradict.
        let absent: BTreeSet<_> = unmatched
            .iter()
            .filter(|(_, target)| matches!(target, targets::Bound::Absent))
            .map(|(binding, _)| binding.key())
            .collect();
        let mut conflicts = BTreeMap::new();
        let mut unresolved = BTreeMap::new();
        for binding in self.interface.bindings().into_iter().flatten() {
            if absent.contains(binding.key()) {
                continue;
            }
            let operation = binding.operation_key();
            let slots = [false, true].map(|output| operation_slot(&operation, output));
            let mut pending: Vec<_> = slots.iter().map(String::as_str).collect();
            let mut reached = BTreeSet::new();
            while let Some(pointer) = pending.pop() {
                check(self.control)?;
                if reached.insert(pointer) {
                    pending.extend(links.get(pointer).into_iter().flatten().map(String::as_str));
                }
            }
            let wider = reached.contains("")
                || reached.contains("/schemas")
                || reached.contains("/operations");
            let used = reached.into_iter().filter_map(|pointer| {
                let token = pointer.strip_prefix("/schemas/")?;
                let key = token.replace("~1", "/").replace("~0", "~");
                changes.get_key_value(key.as_str())
            });
            let (ordinary, wide) = if wider {
                (None, Some(changes.iter()))
            } else {
                (Some(used), None)
            };
            let mut used = ordinary
                .into_iter()
                .flatten()
                .chain(wide.into_iter().flatten())
                .peekable();
            if used.peek().is_none() {
                continue;
            }
            affected_operations.insert(operation.into_owned());
            let mut offered = BTreeSet::new();
            if let Some(index) = targets
                .get(binding.key())
                .filter(|_| !unassessed.contains(binding.key()))
            {
                let sides = self.round.expected.get(binding.key());
                let missing = |side: usize| sides.is_none_or(|parts| parts[side].is_none());
                let mut roots = self.reach(*index, missing(0), missing(1));
                renames::walk_refs(
                    sides.into_iter().flatten().flatten().map(JsonValue::view),
                    self.control,
                    |_, name| {
                        roots.insert(name.into_owned());
                    },
                )?;
                offered = projection::closure(roots, &self.relocated);
            }
            for (&to, (from, row)) in used {
                match (row.contains_key("proposal"), offered.contains(*from)) {
                    (true, false) => {
                        conflicts.insert(to.to_owned(), (*from).clone());
                    }
                    (false, true) => {
                        unresolved.insert(binding.key().to_owned(), (*row).clone());
                    }
                    _ => {}
                }
            }
        }
        self.unassessed_readers.extend(unresolved);
        Ok(conflicts)
    }

    /// A comparison following a differently spelled reference read the
    /// old definition. Recheck retained shapes against the proposed definitions
    /// before calling them current.
    pub(super) fn find_changes_behind_refs(
        &mut self,
        schemas: &[SchemaEntry],
        additions: &BTreeMap<String, J>,
        affected_operations: &BTreeSet<String>,
    ) -> Result<bool, Error> {
        if !schemas
            .iter()
            .any(|(_, _, row)| row.contains_key("proposal"))
        {
            return Ok(false);
        }
        let schema_sites = schemas
            .iter()
            .filter(|(_, _, row)| row["status"] == J::str("current"))
            .filter_map(|(from, to, _)| {
                let offer = self.offer_at(&format!("/schemas/{from}"))?;
                Some((
                    format!("/schemas/{}", crate::request::pointer_token(to)),
                    offer,
                    None,
                ))
            });
        let offered_context = &self.offered_context;
        let operation_sites = self.round.expected.iter().flat_map(|(key, sides)| {
            let binding = self.interface.binding(key).expect("judged binding");
            let operation = binding.operation_key();
            let slots = affected_operations
                .contains(&*operation)
                .then(|| [false, true].map(|output| operation_slot(&operation, output)));
            // A map is judged against the part of the input it takes.
            let taken = [self.round.taken.get(key), None];
            sides
                .iter()
                .zip(slots.into_iter().flatten().zip(taken))
                .filter_map(move |(schema, (slot, taken))| {
                    Some((slot, offered_context.schema(schema.clone()?), taken))
                })
        });
        let mut candidates = Vec::new();
        for (pointer, offered, taken) in schema_sites.chain(operation_sites) {
            check(self.control)?;
            if !self.changed_sites.contains(&pointer)
                && let Some(held) = self.original.document().at(&pointer)
                && held.text().contains('#')
                && offered.schema().semantic_eq(&held.to_owned()) != Some(true)
            {
                candidates.push((pointer, offered, held.to_owned(), taken));
            }
        }
        if candidates.is_empty() {
            return Ok(false);
        }
        // The comparison only needs schema-bearing parts of the document.
        let original = self.original.document();
        let mut definitions = additions.clone();
        for entry in original
            .get("schemas")
            .and_then(JsonRef::members)
            .into_iter()
            .flatten()
        {
            if let Some(name) = entry.name.as_str() {
                definitions.insert(name.into_owned(), J::Raw(entry.value.text().into_owned()));
            }
        }
        for (_, key, row) in schemas {
            if let Some(proposal) = row.get("proposal") {
                let proposed =
                    JsonValue::parse_with_limits(&*proposal.text(), crate::admitted_json_limits())
                        .map_err(limit)?;
                let schema = proposed.get("schema").expect("schema proposal");
                definitions.insert(key.clone(), J::Raw(schema.text().into_owned()));
            }
        }
        let contents = J::from(Row::from([
            ("openbindings", J::str("0.2.0")),
            ("schemas", definitions.into()),
            (
                "operations",
                J::Raw(
                    original
                        .get("operations")
                        .expect("document operations")
                        .text()
                        .into_owned(),
                ),
            ),
        ]));
        let updated = ComparisonContext::new(
            JsonValue::parse_owned_with_limits(
                contents.text().into_bytes(),
                crate::admitted_json_limits(),
            )
            .map_err(limit)?,
        );
        let before = self.changed_sites.len();
        let part = |schema: JsonRef<'_>, taken: Option<&BTreeSet<String>>| {
            let (text, _) = through::only(schema, taken?)?;
            through::parsed(text).ok()
        };
        for (pointer, expected, held, taken) in candidates {
            // Select the retained site in each document. Passing the old
            // node to the new context detaches it, so a self-reference
            // reaches a second copy instead of closing the same cycle.
            let site = updated
                .document()
                .at(&pointer)
                .expect("retained schema site");
            let actual = part(site, taken).unwrap_or_else(|| site.to_owned());
            let actual = updated.schema(actual);
            let held = part(held.view(), taken).unwrap_or(held);
            if self.compare(Some(&expected), Some(&actual)).0 == Verdict::Different
                && self
                    .compare(Some(&expected), Some(&self.original.schema(held)))
                    .0
                    == Verdict::Same
            {
                self.changed_sites.insert(pointer);
            }
        }
        Ok(self.changed_sites.len() != before)
    }
}

pub(super) fn operation_slot(operation: &str, output: bool) -> String {
    let side = if output { "output" } else { "input" };
    format!(
        "/operations/{}/{side}",
        crate::request::pointer_token(operation)
    )
}

fn operation_name(pointer: &str) -> Option<&str> {
    pointer
        .strip_prefix("/operations/")?
        .split_once('/')
        .map(|(name, _)| name)
}

fn contract_pointer(pointer: &str) -> &str {
    let keep = if pointer.starts_with("/operations/") {
        3
    } else {
        2
    };
    pointer
        .match_indices('/')
        .nth(keep)
        .map_or(pointer, |(index, _)| &pointer[..index])
}

fn removes(proposal: JsonRef<'_>, side: &str) -> bool {
    proposal
        .get("remove")
        .and_then(JsonRef::elements)
        .is_some_and(|mut items| items.any(|value| value.as_str().as_deref() == Some(side)))
}

/// Whether this path reverses inclusion. A property name can itself be
/// "not" or "contains". Consume the name as data, never as a keyword.
fn reverses(mut schema: JsonRef<'_>, mut path: &str) -> Option<bool> {
    let mut reversed = false;
    loop {
        let size = schema.members()?.len();
        if path == "/$ref" && size == 1 {
            return Some(reversed);
        }
        if let Some(rest) = path.strip_prefix("/properties/") {
            let (name, _) = rest.split_once('/')?;
            schema = plain_properties(schema)?.at(&format!("/{name}"))?;
            path = &rest[name.len()..];
            continue;
        }
        let keyword =
            if path.starts_with("/not/") && size == 1 + usize::from(schema.get("type").is_some()) {
                "not"
            } else if path.starts_with("/contains/")
                && size == 3 + usize::from(schema.get("type").is_some())
                && schema.get("minContains")?.text() == "0"
                && schema.get("maxContains")?.text() == "0"
            {
                "contains"
            } else {
                return None;
            };
        schema = schema.get(keyword)?;
        path = &path[1 + keyword.len()..];
        reversed = !reversed;
    }
}
