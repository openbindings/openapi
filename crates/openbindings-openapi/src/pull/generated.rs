//! Keep the document's numbers when visiting a new path changes the order in
//! which inline schemas of the same name reach the projector.
use super::*;

/// The projector numbers collisions before applying the per-direction suffix.
fn family(name: &str) -> (&str, &str) {
    let (name, side) = ["-Input", "-Output"]
        .into_iter()
        .find_map(|side| name.strip_suffix(side).map(|base| (base, side)))
        .unwrap_or((name, ""));
    let base = name
        .rsplit_once('_')
        .filter(|(_, n)| n.parse::<usize>().is_ok_and(|n| n >= 2))
        .map_or(name, |(base, _)| base);
    (base, side)
}

impl Pull<'_> {
    pub(super) fn retain_schema_names(
        mut self,
        declared: &BTreeSet<String>,
        bindings: &[(openbindings::Binding, targets::Bound)],
        variants: &BTreeMap<String, usize>,
    ) -> Result<Self, Error> {
        let Some(schemas) = self.original.document().view().get("schemas") else {
            return Ok(self);
        };
        let fixed = |name: &str| {
            name.strip_prefix(self.key_prefix)
                .is_none_or(|n| declared.contains(n))
        };
        let mut groups = BTreeMap::<_, (Vec<&str>, BTreeSet<&str>)>::new();
        for name in self.relocated.keys().filter(|k| !fixed(k)) {
            groups.entry(family(name)).or_default().0.push(name);
        }
        // Only the operations bound to this source provide evidence about
        // which held schemas came from it. Other schemas belong to the author.
        let mut held_names = BTreeSet::new();
        let mut stack = Vec::new();
        let mut offered_roots = BTreeSet::new();
        for (binding, target) in bindings {
            if let targets::Bound::Target(index, _) = target
                && let Some(Ok(proj)) =
                    &self.projections[*variants.get(binding.key()).unwrap_or(index)]
            {
                offered_roots.extend(proj.input_refs.iter().chain(&proj.output_refs).cloned());
            }
            if let Some(operation) = self.interface.operation(binding.operation_key()) {
                for schema in [operation.input(), operation.output()]
                    .into_iter()
                    .flatten()
                {
                    renames::walk_refs(
                        std::iter::once(schema.json().view()),
                        self.control,
                        |_, name| stack.push(name.into_owned()),
                    )?;
                }
            }
        }
        while let Some(key) = stack.pop() {
            if held_names.insert(key.clone())
                && let Some(schema) = schemas.get(&key)
            {
                renames::walk_refs(std::iter::once(schema), self.control, |_, name| {
                    stack.push(name.into_owned())
                })?;
            }
        }
        for name in held_names.iter().map(String::as_str).filter(|n| !fixed(n)) {
            if let Some(group) = groups.get_mut(&family(name))
                && schemas.get(name).is_some()
            {
                group.1.insert(name);
            }
        }
        let mut names = BTreeMap::new();
        let mut occupied = BTreeSet::new();
        let work = Cell::new(self.options.result_bytes);
        for ((base, side), (offered, mut held)) in groups {
            if held.is_empty() || offered.len() == 1 && held.len() == 1 && held.contains(offered[0])
            {
                continue;
            }
            // Preserve the exact projected schema first. Two different inline
            // schemas can compare equal, e.g. a reference and its allOf wrapper.
            let mut unmatched = offered;
            for exact in [true, false] {
                let mut remaining = Vec::new();
                for name in unmatched {
                    let mut target = None;
                    let candidates = held
                        .get(name)
                        .into_iter()
                        .chain(held.iter().filter(|&&n| n != name));
                    for &candidate in candidates {
                        if self.same_generated(name, candidate, exact, &work)? {
                            target = Some(candidate);
                            break;
                        }
                    }
                    if let Some(target) = target {
                        if name != target {
                            names.insert(name.to_owned(), target.to_owned());
                        }
                        occupied.insert(target.to_owned());
                        held.remove(target);
                    } else {
                        remaining.push(name);
                    }
                }
                unmatched = remaining;
            }
            // A newly reached schema can have claimed a number whose old owner
            // we just recognized. Give it a free number for the whole report.
            let mut numbers = 2..;
            for name in unmatched {
                if occupied.contains(name) {
                    let target =
                        self.free_schema_name(base, side, &mut numbers, &fixed, &occupied)?;
                    occupied.insert(target.clone());
                    names.insert(name.to_owned(), target);
                }
            }
        }
        // If an existing operation now needs a new component, its proposed
        // reference must not claim an unrelated schema under the same name.
        // Once it has a free name, positional alignment can still pair it with
        // the alias already used by another operation.
        for name in projection::closure(offered_roots, &self.relocated) {
            if !self.has_schema(&name) || held_names.contains(&name) || names.contains_key(&name) {
                continue;
            }
            let target = self.free_schema_name(&name, "", &mut (2..), &fixed, &occupied)?;
            occupied.insert(target.clone());
            names.insert(name, target);
        }
        if names.is_empty() {
            return Ok(self);
        }
        let tokens = names
            .iter()
            .map(|(k, v)| Ok((k.clone(), text(&format!("#/schemas/{v}"))?.0)))
            .collect::<Result<_, Error>>()?;
        let rewrite = |schema: &mut String, refs: &mut BTreeSet<String>| -> Result<(), Error> {
            if refs.iter().any(|key| names.contains_key(key)) {
                let value =
                    JsonValue::parse_with_limits(schema.as_bytes(), crate::admitted_json_limits())
                        .expect("projected schema");
                if let Some(changed) =
                    renames::named(value.view(), &tokens, &self.sides, self.control)?
                {
                    *schema = changed.text().to_owned();
                }
                *refs = std::mem::take(refs)
                    .into_iter()
                    .map(|key| names.get(&key).cloned().unwrap_or(key))
                    .collect();
            }
            Ok(())
        };
        for projection in self
            .projections
            .iter_mut()
            .flatten()
            .filter_map(|r| r.as_mut().ok())
        {
            rewrite(&mut projection.input, &mut projection.input_refs)?;
            if let Some(output) = &mut projection.output {
                rewrite(output, &mut projection.output_refs)?;
            }
        }
        for (key, mut schema) in std::mem::take(&mut self.relocated) {
            rewrite(&mut schema.schema, &mut schema.refs)?;
            self.relocated
                .insert(names.get(&key).cloned().unwrap_or(key), schema);
        }
        self.offered = offered_document(&self.projections, &self.relocated)?;
        self.offered_context = ComparisonContext::new(self.offered.clone());
        Ok(self)
    }

    fn free_schema_name(
        &self,
        base: &str,
        side: &str,
        numbers: &mut std::ops::RangeFrom<usize>,
        fixed: &impl Fn(&str) -> bool,
        occupied: &BTreeSet<String>,
    ) -> Result<String, Error> {
        for n in numbers {
            check(self.control)?;
            let candidate = format!("{base}_{n}{side}");
            if !self.has_schema(&candidate)
                && !self.relocated.contains_key(&candidate)
                && !fixed(&candidate)
                && !occupied.contains(&candidate)
            {
                return Ok(candidate);
            }
        }
        unreachable!("a finite document reserves finitely many names")
    }

    /// Equal reference text is evidence only when it reaches equal schemas.
    /// Walk matching names once, including guarded recursive components.
    fn same_references(&self, from: &str, budget: &Cell<usize>) -> Result<bool, Error> {
        let mut pending: Vec<_> = self.relocated[from].refs.iter().collect();
        let mut seen = BTreeSet::new();
        while let Some(name) = pending.pop() {
            check(self.control)?;
            if !seen.insert(name) {
                continue;
            }
            let Some(held) = self.interface.schema(name) else {
                return Ok(false);
            };
            let offered = self
                .offer_at(&format!("/schemas/{name}"))
                .expect("relocated reference");
            let held = held.json();
            through::charge(
                budget,
                offered
                    .schema()
                    .text()
                    .len()
                    .saturating_add(held.text().len()),
            )?;
            if offered.schema().semantic_eq(&held) != Some(true) {
                return Ok(false);
            }
            pending.extend(&self.relocated[name].refs);
        }
        Ok(true)
    }

    fn same_generated(
        &self,
        from: &str,
        to: &str,
        exact: bool,
        budget: &Cell<usize>,
    ) -> Result<bool, Error> {
        check(self.control)?;
        // Candidate comparisons share a finite budget, including unsuccessful
        // comparisons. An exhausted search cannot establish a safe permutation.
        let left = self
            .offer_at(&format!("/schemas/{from}"))
            .expect("projected schema");
        let right = self
            .original
            .schema(self.interface.schema(to).expect("held schema").json());
        let bytes = left
            .schema()
            .text()
            .len()
            .saturating_add(right.schema().text().len())
            .max(128);
        through::charge(budget, bytes)?;
        let same_text = left.schema().semantic_eq(right.schema()) == Some(true);
        if same_text && self.same_references(from, budget)? {
            return Ok(true);
        }
        if exact {
            return Ok(false);
        }
        let max_work = bytes.saturating_mul(16).max(MIN_RENAME_WORK);
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(max_work);
        Ok(identical_with_references_and_control(
            Some(&left),
            Some(&right),
            &|_| false,
            &limits,
            self.control,
        )
        .unwrap_or(false))
    }
}
