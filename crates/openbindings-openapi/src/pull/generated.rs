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

struct Shape {
    text: String,
    refs: BTreeMap<String, String>,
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
        let key_prefix = self.key_prefix;
        let fixed = |name: &str| {
            name.strip_prefix(key_prefix)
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
        self.place_schemas(&names)?;
        let names = self.displaced_names(&held_names, &fixed)?;
        self.place_schemas(&names)?;
        Ok(self)
    }

    /// A source name is available only after assigning the schemas that can
    /// keep an existing contract. This applies to declared names as well as
    /// numbered inline schemas. Evaluate candidates in the original graphs,
    /// then apply the resulting permutation in one step.
    fn displaced_names(
        &self,
        held: &BTreeSet<String>,
        fixed: &impl Fn(&str) -> bool,
    ) -> Result<BTreeMap<String, String>, Error> {
        let mut displaced = BTreeSet::new();
        for key in self.relocated.keys().filter(|key| held.contains(*key)) {
            check(self.control)?;
            if self.schema_verdict(key).0 != Verdict::Same {
                displaced.insert(key.as_str());
            }
        }
        if displaced.is_empty() {
            return Ok(BTreeMap::new());
        }

        let budget = Cell::new(self.options.result_bytes);
        let offered = self.schema_shapes(self.offered.view().get("schemas"), &budget)?;
        let original =
            self.schema_shapes(self.original.document().view().get("schemas"), &budget)?;
        let mut shapes = BTreeMap::<_, Vec<_>>::new();
        for (name, shape) in &offered {
            if !self.has_schema(name) || displaced.contains(name.as_str()) {
                shapes.entry(&shape.text).or_default().push(name.as_str());
            }
        }
        let mut matches = renames::Correspondences::default();
        let mut proved = BTreeSet::new();
        for target in held {
            if self.relocated.contains_key(target) && !displaced.contains(target.as_str()) {
                continue;
            }
            let Some(shape) = original.get(target) else {
                continue;
            };
            if let Some(candidates) = shapes.get(&shape.text) {
                for &source in candidates {
                    if source != target
                        && self.same_graph(source, target, &offered, &original, &mut proved)?
                    {
                        matches.insert(&(source.to_owned(), target.clone()));
                    }
                }
            }
        }
        let mut names: BTreeMap<_, _> = matches
            .pairs()
            .filter(|(from, to)| !matches.ambiguous(from, to))
            .collect();
        let mut occupied: BTreeSet<_> = names.values().cloned().collect();
        for target in occupied.clone() {
            if self.relocated.contains_key(&target) && !names.contains_key(&target) {
                let next = self.free_schema_name(&target, "", &mut (2..), fixed, &occupied)?;
                occupied.insert(next.clone());
                names.insert(target, next);
            }
        }
        Ok(names)
    }

    fn schema_shapes(
        &self,
        schemas: Option<JsonRef<'_>>,
        budget: &Cell<usize>,
    ) -> Result<BTreeMap<String, Shape>, Error> {
        let mut result = BTreeMap::new();
        for schema in schemas.and_then(JsonRef::members).into_iter().flatten() {
            check(self.control)?;
            let Some(name) = schema.name.as_str() else {
                continue;
            };
            let root = schema.value.location();
            let Some(root) = root.pointer().and_then(|p| p.as_str()) else {
                continue;
            };
            let mut tokens = BTreeMap::new();
            let mut refs = BTreeMap::new();
            renames::walk_refs(
                std::iter::once(schema.value),
                self.control,
                |site, target| {
                    if let Some(pointer) = site
                        .location()
                        .pointer()
                        .and_then(|p| p.as_str())
                        .and_then(|p| p.strip_prefix(root))
                    {
                        refs.insert(pointer.to_owned(), target.to_string());
                    }
                    tokens.insert(target.into_owned(), String::from(r##""#/schemas/Shape""##));
                },
            )?;
            let value = renames::named(schema.value, &tokens, budget, self.control)?;
            let view = value.as_ref().map_or(schema.value, JsonValue::view);
            let without_annotations = renames::without_openapi_annotations(view, self.control)?;
            if let Ok(value) =
                serde_json_compat::from_str::<serde_json_compat::Value>(without_annotations.text())
            {
                result.insert(
                    name.to_owned(),
                    Shape {
                        text: value.to_string(),
                        refs,
                    },
                );
            }
        }
        Ok(result)
    }

    /// Exact schema graphs can be carried under different names, including
    /// recursion. A matching local shape alone does not prove that its
    /// references reach equivalent schemas.
    fn same_graph<'s>(
        &self,
        from: &'s str,
        to: &'s str,
        offered: &'s BTreeMap<String, Shape>,
        original: &'s BTreeMap<String, Shape>,
        proved: &mut BTreeSet<(&'s str, &'s str)>,
    ) -> Result<bool, Error> {
        let mut pending = vec![(from, to)];
        let mut seen = BTreeSet::new();
        while let Some(pair) = pending.pop() {
            check(self.control)?;
            if proved.contains(&pair) || !seen.insert(pair) {
                continue;
            }
            let (Some(a), Some(b)) = (offered.get(pair.0), original.get(pair.1)) else {
                return Ok(false);
            };
            if a.text != b.text || a.refs.keys().ne(b.refs.keys()) {
                return Ok(false);
            }
            pending.extend(
                a.refs
                    .values()
                    .zip(b.refs.values())
                    .map(|(a, b)| (a.as_str(), b.as_str())),
            );
        }
        proved.extend(seen);
        Ok(true)
    }

    /// Use fresh names for any offered graph that would otherwise need to replace
    /// a held schema. References to a held name can then keep resolving there,
    /// for any selection of proposals, including unassessed bindings.
    pub(super) fn protect_schema_names(&mut self) -> Result<(), Error> {
        let mut dependents = BTreeMap::<_, Vec<_>>::new();
        let mut pending = Vec::new();
        for (key, schema) in &self.relocated {
            check(self.control)?;
            if self.has_schema(key) && self.schema_verdict(key).0 != Verdict::Same {
                pending.push(key.as_str());
            }
            for dependency in &schema.refs {
                if !self.has_schema(dependency) {
                    if self.has_schema(key) {
                        pending.push(key.as_str());
                    }
                } else {
                    dependents
                        .entry(dependency.as_str())
                        .or_default()
                        .push(key.as_str());
                }
            }
        }
        let mut names = BTreeMap::new();
        let mut occupied = BTreeSet::new();
        while let Some(key) = pending.pop() {
            check(self.control)?;
            if names.contains_key(key) {
                continue;
            }
            let fixed = |name: &str| {
                self.source_names
                    .contains(name.strip_prefix(self.key_prefix).unwrap_or(name))
            };
            let target = self.free_schema_name(key, "", &mut (2..), &fixed, &occupied)?;
            occupied.insert(target.clone());
            names.insert(key.to_owned(), target);
            pending.extend(
                dependents
                    .get(key)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|key| self.has_schema(key)),
            );
        }
        self.place_schemas(&names)
    }

    fn place_schemas(&mut self, names: &BTreeMap<String, String>) -> Result<(), Error> {
        if names.is_empty() {
            return Ok(());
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
        self.schema_verdicts.get_mut().clear();
        Ok(())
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
