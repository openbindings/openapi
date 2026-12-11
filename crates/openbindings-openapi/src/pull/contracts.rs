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
                .entry(binding.operation_key().to_owned())
                .or_default()
                .push(binding);
        }
        let inventory = self.reference_report();
        let mut referred = BTreeSet::new();
        if let ReferenceReport::Complete { references } = inventory {
            for reference in references {
                check(self.control)?;
                if let ReferenceResolution::Located { target, .. } = &reference.resolution
                    && let Some(operation) = target.pointer.as_str().and_then(operation_name)
                    && reference.location.pointer.as_str().and_then(operation_name)
                        != Some(operation)
                {
                    referred.insert(operation);
                }
            }
        }
        let mut blocked = BTreeSet::new();
        let mut checked = BTreeSet::new();
        for entry in self
            .round
            .existing
            .iter()
            .filter(|row| row.0.contains(r#""proposal":"#))
        {
            check(self.control)?;
            let row = JsonValue::parse_with_limits(&entry.0, crate::admitted_json_limits())
                .map_err(limit)?;
            let (Some(binding), Some(proposal)) =
                (self.binding_in(row.view()), row.get("proposal"))
            else {
                continue;
            };
            let operation = binding.operation_key();
            let peers = &bindings[operation];
            for (index, side) in ["input", "output"].into_iter().enumerate() {
                let value = proposal.get(side);
                if value.is_none() && !removes(proposal, side) {
                    continue;
                }
                if !referred.contains(operation) && peers.len() > 1 {
                    let old = self
                        .original
                        .document()
                        .at(&operation_slot(operation, index == 1));
                    let mut named = false;
                    renames::walk_refs(old.into_iter().chain(value), self.control, |_, _| {
                        named = true
                    })?;
                    if !named {
                        continue;
                    }
                }
                if !checked.insert((
                    operation.to_owned(),
                    index,
                    value.map(|schema| schema.text().to_owned()),
                )) {
                    continue;
                }
                if referred.contains(operation)
                    || matches!(inventory, ReferenceReport::Incomplete { .. })
                    || peers.len() > 1
                        && peers.iter().any(|peer| {
                            self.round.expected.get(peer.key()).is_none_or(|parts| {
                                let expected = parts[index].as_ref();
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
                    blocked.insert(operation.to_owned());
                }
            }
        }
        if blocked.is_empty() {
            return Ok(());
        }
        for row in &mut self.round.existing {
            let value = JsonValue::parse_with_limits(&row.0, crate::admitted_json_limits())
                .map_err(limit)?;
            let Some(binding) = value
                .get("binding")
                .and_then(JsonRef::as_str)
                .and_then(|key| self.interface.binding(key))
            else {
                continue;
            };
            if !blocked.contains(binding.operation_key()) {
                continue;
            }
            self.round.expected.remove(binding.key());
            let mut guarded = unassessed(
                "operation-contract-shared",
                "Pull could not establish that changing this operation's schema would preserve the contracts that share it. Give the dependent bindings their own operations or schemas.",
                Remedy::obi_document(format!("/operations/{}", binding.operation_key())).stated(),
            )?;
            guarded.insert("binding", text(binding.key())?);
            if let Some(notices) = value.get("notices") {
                guarded.insert("notices", Json(notices.text().to_owned()));
            }
            let replacement = object(guarded)?;
            self.round.report += row.0.len();
            if replacement.0.len() > self.round.report {
                return Err(Error::new(
                    ErrorKind::Limit,
                    "pull-report-limit",
                    Remedy::implementation_limit("result_bytes"),
                ));
            }
            self.round.report -= replacement.0.len();
            *row = replacement;
        }
        Ok(())
    }

    fn binding_in(&self, row: JsonRef<'_>) -> Option<openbindings::Binding> {
        self.interface.binding(row.get("binding")?.as_str()?)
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
            .filter(|(_, _, row)| row["status"].0 != r#""current""#)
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
            .filter(|row| row.0.contains(r#""status":"unassessed""#))
        {
            let value = JsonValue::parse_with_limits(&row.0, crate::admitted_json_limits())
                .map_err(limit)?;
            unassessed.extend(
                value
                    .get("binding")
                    .and_then(JsonRef::as_str)
                    .map(str::to_owned),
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
            let slots = [false, true].map(|output| operation_slot(binding.operation_key(), output));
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
            let used = reached
                .into_iter()
                .filter_map(|pointer| changes.get_key_value(pointer.strip_prefix("/schemas/")?));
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
            affected_operations.insert(binding.operation_key().to_owned());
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
        additions: &BTreeMap<String, Json>,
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
            .filter(|(_, _, row)| row["status"].0 == r#""current""#)
            .filter_map(|(from, to, _)| {
                let offer = self.offer_at(&format!("/schemas/{from}"))?;
                Some((format!("/schemas/{to}"), offer))
            });
        let offered_context = &self.offered_context;
        let operation_sites = self.round.expected.iter().flat_map(|(key, sides)| {
            let binding = self.interface.binding(key).expect("judged binding");
            sides.iter().enumerate().filter_map(move |(side, schema)| {
                affected_operations
                    .contains(binding.operation_key())
                    .then_some(())?;
                Some((
                    operation_slot(binding.operation_key(), side == 1),
                    offered_context.schema(schema.clone()?),
                ))
            })
        });
        let mut candidates = Vec::new();
        for (pointer, offered) in schema_sites.chain(operation_sites) {
            check(self.control)?;
            if !self.changed_sites.contains(&pointer)
                && let Some(held) = self.original.document().at(&pointer)
                && held.text().contains('#')
                && offered.schema().semantic_eq(&held.to_owned()) != Some(true)
            {
                candidates.push((pointer, offered, held.to_owned()));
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
                definitions.insert(name.to_owned(), Json(entry.value.text().to_owned()));
            }
        }
        for (_, key, row) in schemas {
            if let Some(proposal) = row.get("proposal") {
                let proposed =
                    JsonValue::parse_with_limits(&proposal.0, crate::admitted_json_limits())
                        .map_err(limit)?;
                let schema = proposed.get("schema").expect("schema proposal");
                definitions.insert(key.clone(), Json(schema.text().to_owned()));
            }
        }
        let contents = object(BTreeMap::from([
            ("openbindings", text("0.2.0")?),
            ("schemas", map(&definitions)?),
            (
                "operations",
                Json(
                    original
                        .get("operations")
                        .expect("document operations")
                        .text()
                        .to_owned(),
                ),
            ),
        ]))?;
        let updated = ComparisonContext::new(
            JsonValue::parse_owned_with_limits(
                contents.0.into_bytes(),
                crate::admitted_json_limits(),
            )
            .map_err(limit)?,
        );
        let before = self.changed_sites.len();
        for (pointer, expected, held) in candidates {
            let actual = updated.schema(held.clone());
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
    format!("/operations/{operation}/{side}")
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
        .is_some_and(|mut items| items.any(|value| value.as_str() == Some(side)))
}
