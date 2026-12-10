//! Check the contracts that can change behind a reference before offering edits.
use super::*;
use openbindings::{Edit, ReferenceReport, ReferenceResolution};

impl Pull<'_> {
    /// A proposal changes the operation slot, which can also realize a different
    /// binding. Preserve the slot if a single write cannot satisfy both targets.
    pub(super) fn guard_binding_edits(&mut self) -> Result<(), Error> {
        if !self.edits_slots {
            return Ok(());
        }
        let mut bindings = BTreeMap::<_, Vec<_>>::new();
        for binding in self.interface.bindings().into_iter().flatten() {
            bindings
                .entry(binding.operation_key().to_owned())
                .or_default()
                .push(binding);
        }
        let mut referred = BTreeSet::new();
        let references = match self.interface.document().references() {
            ReferenceReport::Complete { references } => Some(references),
            ReferenceReport::Incomplete { .. } => None,
        };
        if let Some(references) = &references {
            for reference in references {
                check(self.control)?;
                if let ReferenceResolution::Located { target, .. } = &reference.resolution
                    && let Some(target) = target.pointer.as_str()
                    && let Some((operation, _)) = target
                        .strip_prefix("/operations/")
                        .and_then(|p| p.split_once('/'))
                    && reference.location.pointer.as_str().is_none_or(|site| {
                        site.strip_prefix("/operations/")
                            .and_then(|p| p.split_once('/'))
                            .is_none_or(|(owner, _)| owner != operation)
                    })
                {
                    referred.insert(operation);
                }
            }
        }
        let mut blocked = BTreeSet::new();
        for row in &self.existing {
            check(self.control)?;
            if !row.0.contains(r#""proposal":"#) {
                continue;
            }
            let row = JsonValue::parse_with_limits(&row.0, crate::admitted_json_limits())
                .map_err(limit)?;
            let Some(binding) = self.binding_in(row.view()) else {
                continue;
            };
            let Some(proposal) = row.get("proposal") else {
                continue;
            };
            for (index, side) in ["input", "output"].into_iter().enumerate() {
                let value = proposal.get(side);
                if value.is_none() && !removes(proposal, side) {
                    continue;
                }
                let operation = binding.operation_key();
                if referred.contains(operation) {
                    blocked.insert(operation.to_owned());
                    continue;
                }
                if bindings[operation].len() == 1 && references.is_some() {
                    continue;
                }
                let old = self
                    .original
                    .document()
                    .at(&format!("/operations/{operation}/{side}"));
                let mut named = false;
                renames::walk_refs(old.into_iter().chain(value), self.control, |_, _| {
                    named = true
                })?;
                if !named {
                    continue;
                }
                if references.is_none() {
                    blocked.insert(operation.to_owned());
                    continue;
                }
                let proposed = value.map(|v| self.offered_context.schema(v.to_owned()));
                for peer in bindings[operation]
                    .iter()
                    .filter(|peer| peer.key() != binding.key())
                {
                    let Some(expected) = self
                        .expected
                        .get(peer.key())
                        .and_then(|sides| sides[index].as_ref())
                    else {
                        blocked.insert(operation.to_owned());
                        break;
                    };
                    let expected = self.offered_context.schema(expected.clone());
                    if !self.same_contract(proposed.as_ref(), Some(&expected))? {
                        blocked.insert(operation.to_owned());
                        break;
                    }
                }
            }
        }
        if blocked.is_empty() {
            return Ok(());
        }
        for row in &mut self.existing {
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
            self.expected.remove(binding.key());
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
            self.report += row.0.len();
            if replacement.0.len() > self.report {
                return Err(Error::new(
                    ErrorKind::Limit,
                    "pull-report-limit",
                    Remedy::implementation_limit("result_bytes"),
                ));
            }
            self.report -= replacement.0.len();
            *row = replacement;
        }
        Ok(())
    }

    fn binding_in(&self, row: JsonRef<'_>) -> Option<openbindings::Binding> {
        self.interface.binding(row.get("binding")?.as_str()?)
    }

    pub(super) fn safe_schema_edits(
        &self,
        schemas: &[(String, BTreeMap<&'static str, Json>)],
        additions: &BTreeMap<String, Json>,
    ) -> Result<bool, Error> {
        let writes: Vec<_> = schemas
            .iter()
            .filter_map(|(key, row)| Some((key.as_str(), &row.get("proposal")?.0)))
            .collect();
        if writes.is_empty() {
            return Ok(true);
        }
        let document = self.interface.document();
        let ReferenceReport::Complete { references } = document.references() else {
            return Ok(false);
        };
        let mut readers = BTreeMap::<_, Vec<_>>::new();
        for reference in &references {
            check(self.control)?;
            if let ReferenceResolution::Located {
                target,
                dynamic_lookup,
            } = &reference.resolution
            {
                let (Some(site), Some(target)) =
                    (reference.location.pointer.as_str(), target.pointer.as_str())
                else {
                    return Ok(false);
                };
                if *dynamic_lookup {
                    return Ok(false);
                }
                readers
                    .entry(contract_pointer(target))
                    .or_default()
                    .push(contract_pointer(site));
            }
        }

        let mut by_name = BTreeMap::new();
        let mut affected = BTreeSet::new();
        let budget = Cell::new(self.options.result_bytes);
        for (key, _) in &writes {
            let mut pending = vec![format!("/schemas/{key}")];
            let mut seen = BTreeSet::new();
            while let Some(pointer) = pending.pop() {
                check(self.control)?;
                if !seen.insert(pointer.clone()) {
                    continue;
                }
                if pointer.starts_with("/operations/") {
                    affected.insert(pointer.clone());
                }
                let next = readers.get(pointer.as_str()).into_iter().flatten();
                let wider = readers.get("").into_iter().flatten().chain(
                    readers
                        .get(if pointer.starts_with("/schemas/") {
                            "/schemas"
                        } else {
                            "/operations"
                        })
                        .into_iter()
                        .flatten(),
                );
                pending.extend(next.chain(wider).map(|p| (*p).to_owned()));
            }
            by_name.insert(*key, seen);
        }
        if affected.is_empty() {
            return Ok(true);
        }

        let mut individual = BTreeMap::new();
        let mut edits = Vec::new();
        for (key, proposal) in writes {
            let proposal = JsonValue::parse_with_limits(proposal, crate::admitted_json_limits())
                .map_err(limit)?;
            let schema = proposal.get("schema").expect("schema proposal").to_owned();
            let edit = Edit::set(&["schemas", key], schema);
            edits.push(edit.clone());
            individual.insert(key, edit);
        }
        let mut new_schemas = Vec::new();
        for (name, value) in additions {
            let value = JsonValue::parse_with_limits(&value.0, crate::admitted_json_limits())
                .map_err(limit)?;
            new_schemas.push(Edit::set(&["schemas", name], value));
        }
        let Ok(with_additions) = document.edit(&new_schemas) else {
            return Ok(false);
        };

        let mut slots = BTreeMap::<String, Edit>::new();
        for row in &self.existing {
            let row = JsonValue::parse_with_limits(&row.0, crate::admitted_json_limits())
                .map_err(limit)?;
            let Some(proposal) = row.get("proposal") else {
                continue;
            };
            let Some(binding) = self.binding_in(row.view()) else {
                continue;
            };
            for side in ["input", "output"] {
                let path = format!("/operations/{}/{side}", binding.operation_key());
                let edit = if let Some(schema) = proposal.get(side) {
                    Edit::set_at(path.as_str(), schema.to_owned())
                } else if removes(proposal, side) {
                    Edit::remove_at(path.as_str())
                } else {
                    continue;
                };
                if slots.insert(path, edit).is_some() {
                    return Ok(false);
                }
            }
        }
        edits.extend(slots.into_values());
        let Ok(after) = with_additions.edit(&edits) else {
            return Ok(false);
        };
        let after = ComparisonContext::new(after.value().clone());

        let mut checks = BTreeMap::<String, Vec<_>>::new();
        for binding in self.interface.bindings().into_iter().flatten() {
            for (index, side) in ["input", "output"].into_iter().enumerate() {
                let pointer = format!("/operations/{}/{side}", binding.operation_key());
                if !affected.contains(&pointer) {
                    continue;
                }
                let Some(target) = self
                    .expected
                    .get(binding.key())
                    .and_then(|sides| sides[index].as_ref())
                else {
                    return Ok(false);
                };
                let target = self.offered_context.schema(target.clone());
                if !self.equal_contract(&after, &pointer, Some(&target))? {
                    return Ok(false);
                }
                checks.entry(pointer).or_default().push(target);
            }
        }
        for (key, edit) in individual {
            check(self.control)?;
            if through::charge(&budget, self.original.document().text().len()).is_err() {
                return Ok(false);
            }
            // Other proposed schemas are still held in a named apply.
            let Ok(single) = with_additions.edit(&[edit]) else {
                return Ok(false);
            };
            let single = ComparisonContext::new(single.value().clone());
            for (pointer, targets) in checks.iter().filter(|(p, _)| by_name[key].contains(*p)) {
                let old = self
                    .original
                    .document()
                    .at(pointer)
                    .map(|schema| self.original.schema(schema.to_owned()));
                if self.equal_contract(&single, pointer, old.as_ref())? {
                    continue;
                }
                for target in targets {
                    if !self.equal_contract(&single, pointer, Some(target))? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    fn equal_contract(
        &self,
        context: &ComparisonContext,
        pointer: &str,
        expected: Option<&SchemaInput>,
    ) -> Result<bool, Error> {
        let actual = context
            .document()
            .at(pointer)
            .map(|schema| context.schema(schema.to_owned()));
        self.same_contract(actual.as_ref(), expected)
    }

    fn same_contract(
        &self,
        actual: Option<&SchemaInput>,
        expected: Option<&SchemaInput>,
    ) -> Result<bool, Error> {
        let equal = identical_with_references_and_control(
            actual,
            expected,
            &|_| false,
            &ComparisonLimits::default(),
            self.control,
        );
        check(self.control)?;
        Ok(equal == Ok(true))
    }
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
