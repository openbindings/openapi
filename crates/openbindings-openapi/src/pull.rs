//! Source pull: what one source of either kind offers, as additions and a report against
//! the original document.
//!
//! Each operation this implementation can represent is offered as an operation and a
//! binding whose key is the operation's generated key (see [`crate::naming`]). The
//! offered operation carries the Operation Object's documentation and the native request
//! as its input schema; no output schema is projected. Existing bindings of the source
//! are matched to targets by their `{path, method}` data, never by position.
use crate::{
    Error, ErrorKind, OpenApi, analysis,
    binding::{BindingData, Unacted},
    check,
};
use openbindings::{ConformantDocument, JsonValue, WorkControl};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonLimits, SchemaInput, identical_with_control,
};
use openbindings_source_pull::{
    CancellationToken, PullFailure, PullRequest, PullResult, SourcePuller,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::{Ready, ready},
};

const PROFILE_UNSUPPORTED: &str = "This implementation cannot faithfully represent the declared operation profile; the target is not declared invalid or excluded by a kind rule";
const KEY_UNRESOLVED: &str = "No generated operation key is unique for this target; the target is not declared invalid or excluded by a kind rule";
const KEY_OCCUPIED: &str = "The document already has a binding under this target's generated key.";
const COMPARISON: &str =
    "The operation's schemas could not be compared with what the source offers.";
const CONFLICT: &str =
    "The document already identifies an operation by this key, with other schemas.";
const LOSSY: &str = "The input schema describes the native request; source value constraints and response schemas are not fully projected";
const INVENTORY: &str = "The supplied resources and implemented interaction profile do not establish every source unit; no empty/full inventory claim is made";

impl<T> SourcePuller for OpenApi<T> {
    type Error = Error;
    type Pull<'a>
        = Ready<Result<PullResult, PullFailure<Error>>>
    where
        Self: 'a;
    fn handle_pull_source(
        &self,
        request: PullRequest,
        control: CancellationToken,
    ) -> Self::Pull<'_> {
        ready(self.pull(&request, &control).map_err(|error| {
            if error.kind() == ErrorKind::Cancelled {
                PullFailure::Cancelled
            } else {
                PullFailure::Operational(error)
            }
        }))
    }
}

impl<T> OpenApi<T> {
    fn pull(
        &self,
        request: &PullRequest,
        control: &CancellationToken,
    ) -> Result<PullResult, Error> {
        let interface = request.interface();
        let source = interface
            .source(request.source())
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing-source"))?;
        let prepared = self.prepare(source.kind(), source.data().as_ref(), control)?;
        let mut pull = Pull::new(
            interface,
            request.source(),
            &prepared,
            control,
            self.options.result_bytes,
        );
        let bound = pull.account_existing()?;
        for (index, unit) in prepared.units.iter().enumerate() {
            check(control)?;
            if !bound.contains(&index) {
                pull.offer(unit)?;
            }
        }
        #[cfg(test)]
        self.comparisons
            .fetch_add(pull.compared.get(), std::sync::atomic::Ordering::Relaxed);
        pull.finish(self.options.result_bytes)
    }
}

/// How an offered schema slot compares with an existing one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Same,
    Different,
    /// The comparison could not finish, as on a reference cycle or an unresolved reference.
    Unassessed,
}

/// What one existing binding of the pulled source binds.
enum Bound<'p> {
    /// Its data is not this kind's target form.
    Unrecognized,
    /// A target form naming no operation the source enumerates.
    Absent,
    /// Data naming a target that is not valid under the kind.
    Invalid(usize),
    /// A target with a JSONata expression, which this implementation does not evaluate.
    Adapted(usize),
    /// A target whose input passes through a member map, which a pull does not compare.
    Mapped(usize),
    /// The target form for this operation, with the native request as its input.
    Target(usize, &'p analysis::Unit),
}
impl Bound<'_> {
    /// The enumerated target the binding binds, if any.
    fn target(&self) -> Option<usize> {
        match self {
            Self::Unrecognized | Self::Absent => None,
            Self::Invalid(index)
            | Self::Adapted(index)
            | Self::Mapped(index)
            | Self::Target(index, _) => Some(*index),
        }
    }
}

struct Pull<'a> {
    interface: &'a ConformantDocument,
    source: &'a str,
    prepared: &'a analysis::Prepared,
    control: &'a dyn WorkControl,
    /// The original document, against which its schemas' references resolve.
    original: ComparisonContext,
    operations: BTreeMap<String, Json>,
    bindings: BTreeMap<String, Json>,
    added: Vec<Json>,
    existing: Vec<Json>,
    omitted: Vec<Json>,
    /// What remains of the report's own budget, `Options.result_bytes`, beside the
    /// additions' bound. Every report entry is charged as it is written, and a schema an
    /// entry copies is checked against what remains before it is copied, so bindings that
    /// each copy one proposal cannot build more than the budget.
    report: usize,
    /// How an existing operation's input compares with a target's native request, by the
    /// operation's key and the target, so bindings sharing both are compared once.
    judged: BTreeMap<(String, usize), Slot>,
    /// Schema comparisons made.
    #[cfg(test)]
    compared: std::cell::Cell<usize>,
}
impl<'a> Pull<'a> {
    fn new(
        interface: &'a ConformantDocument,
        source: &'a str,
        prepared: &'a analysis::Prepared,
        control: &'a dyn WorkControl,
        report: usize,
    ) -> Self {
        Self {
            interface,
            source,
            prepared,
            control,
            original: ComparisonContext::new(interface.document().value().clone()),
            operations: BTreeMap::new(),
            bindings: BTreeMap::new(),
            added: Vec::new(),
            existing: Vec::new(),
            omitted: Vec::new(),
            report,
            judged: BTreeMap::new(),
            #[cfg(test)]
            compared: Default::default(),
        }
    }

    /// Whether `bytes` more fit the report's budget, checked before they are copied.
    fn room(&self, bytes: usize) -> Result<(), Error> {
        if bytes > self.report {
            return Err(Error::new(ErrorKind::Limit, "pull-report-limit"));
        }
        Ok(())
    }
    /// Charge one written report entry to the report's budget.
    fn charge(&mut self, entry: &Json) -> Result<(), Error> {
        self.room(entry.0.len())?;
        self.report -= entry.0.len();
        Ok(())
    }

    /// Report every binding of the pulled source, and return the targets they bind.
    fn account_existing(&mut self) -> Result<BTreeSet<usize>, Error> {
        let (interface, source) = (self.interface, self.source);
        let mut bound = BTreeSet::new();
        for binding in interface
            .bindings()
            .into_iter()
            .flatten()
            .filter(|b| b.source_key() == source)
        {
            check(self.control)?;
            let target = self.bound(&binding);
            bound.extend(target.target());
            let mut entry = match target {
                Bound::Unrecognized => unmatched(
                    "binding-data-unrecognized",
                    "The binding's data is not a target of this kind.",
                )?,
                Bound::Absent => unmatched(
                    "target-absent",
                    "The source has no operation at the binding's path and method.",
                )?,
                Bound::Invalid(_) => unassessed(
                    "binding-data-invalid",
                    "The binding's data is not valid under the kind.",
                )?,
                Bound::Adapted(_) => unassessed(
                    "adaptation-unimplemented",
                    "The binding carries a JSONata expression, which this implementation does not evaluate.",
                )?,
                Bound::Mapped(_) => unassessed(
                    "input-map-not-assessed",
                    "The binding maps input members into the request; a pull compares only operations whose input is the native request.",
                )?,
                Bound::Target(index, unit) => self.judge(&binding.operation(), index, unit)?,
            };
            entry.insert("binding", text(binding.key())?);
            let entry = object(entry)?;
            self.charge(&entry)?;
            self.existing.push(entry);
        }
        Ok(bound)
    }

    fn bound(&self, binding: &openbindings::Binding) -> Bound<'a> {
        let Some(data) = binding.data() else {
            return Bound::Unrecognized;
        };
        let target = |name| data.get(name).and_then(|v| v.as_str());
        let (Some(path), Some(method)) = (target("path"), target("method")) else {
            return Bound::Unrecognized;
        };
        // The prepared source's index finds the target, so matching existing bindings
        // stays linear in the bindings.
        let Some((index, _)) = self.prepared.unit(path, method) else {
            return Bound::Absent;
        };
        // `media`, `failure` keys and `x-` members leave the input as the native request.
        match BindingData::read(data.view()) {
            Err(Unacted::Invalid) => Bound::Invalid(index),
            Err(Unacted::Expression) => Bound::Adapted(index),
            Ok(data) if data.input.is_some() => Bound::Mapped(index),
            Ok(_) => Bound::Target(index, &self.prepared.units[index]),
        }
    }

    /// Compare an existing operation a target's binding realizes with what the source
    /// offers for that target, `index`.
    fn judge(
        &mut self,
        operation: &openbindings::Operation,
        index: usize,
        unit: &analysis::Unit,
    ) -> Result<BTreeMap<&'static str, Json>, Error> {
        let profile = match unit.projected() {
            Ok(profile) => profile,
            Err(reason) => return unassessed(reason, PROFILE_UNSUPPORTED),
        };
        // No output schema is projected, so an author's output cannot be judged.
        if operation.output().is_some() {
            return unassessed(
                "output-not-projected",
                "The operation declares an output schema; this implementation projects none, so it cannot judge it.",
            );
        }
        let pair = (operation.key().to_owned(), index);
        let slot = match self.judged.get(&pair) {
            Some(slot) => *slot,
            None => {
                let slot = self.input(operation, &profile.input_schema);
                self.judged.insert(pair, slot);
                slot
            }
        };
        match slot {
            Slot::Same => Ok(BTreeMap::from([("status", text("current")?)])),
            Slot::Unassessed => unassessed("comparison-unavailable", COMPARISON),
            // A projection that leaves out source constraints cannot judge an author's
            // input that differs from it.
            Slot::Different if profile.input_loss => unassessed(
                "schema-contract-not-projected",
                "The operation's input differs from the native request this implementation projects, which does not carry every source constraint.",
            ),
            Slot::Different => {
                self.room(profile.input_schema.text().len())?;
                let proposal = object(BTreeMap::from([(
                    "input",
                    Json::exact(&profile.input_schema),
                )]))?;
                Ok(BTreeMap::from([
                    ("status", text("stale")?),
                    ("change", text("dangerous")?),
                    ("proposal", proposal),
                    (
                        "message",
                        text(
                            "The operation's input differs from the native request the source now describes.",
                        )?,
                    ),
                ]))
            }
        }
    }

    /// How the existing operation's input compares with the offered native request.
    fn input(&self, operation: &openbindings::Operation, offered: &JsonValue) -> Slot {
        let offered = SchemaInput::new(offered.clone(), offered.clone());
        let existing = operation
            .input()
            .map(|schema| self.original.schema(schema.json()));
        self.slot(Some(&offered), existing.as_ref())
    }
    /// How an offered slot compares with an existing one under the comparison profile.
    ///
    /// The source puller's reference rule keeps a reference unexpanded only when both sides
    /// spell it at the same place and the report accounts for its target. The offered
    /// schemas carry no references (the native request projection writes none) and a pull
    /// offers no `schemas` entries, so no reference is ever kept, every one is followed, and
    /// the rule is the profile's identical mode. Which targets the report accounts for
    /// cannot change any result, so none are tracked.
    fn slot(&self, offered: Option<&SchemaInput>, existing: Option<&SchemaInput>) -> Slot {
        #[cfg(test)]
        self.compared.set(self.compared.get() + 1);
        let limits = ComparisonLimits::default();
        match identical_with_control(offered, existing, &limits, self.control) {
            Ok(true) => Slot::Same,
            Ok(false) => Slot::Different,
            Err(_) => Slot::Unassessed,
        }
    }

    /// Offer one target no existing binding of the source binds.
    fn offer(&mut self, unit: &analysis::Unit) -> Result<(), Error> {
        let (profile, key) = match (unit.projected(), &unit.key) {
            (Err(reason), key) => {
                return self.omit(key.as_deref(), reason, PROFILE_UNSUPPORTED, unit);
            }
            (Ok(_), None) => {
                return self.omit(None, "operation-key-unresolved", KEY_UNRESOLVED, unit);
            }
            (Ok(profile), Some(key)) => (profile, key.as_str()),
        };
        if self.interface.binding(key).is_some() {
            return self.omit(Some(key), "binding-key-occupied", KEY_OCCUPIED, unit);
        }
        let (realized, reused) = match self.interface.resolve_operation(key) {
            None => {
                let operation = operation(&unit.metadata, profile)?;
                self.operations.insert(key.to_owned(), operation);
                (key.to_owned(), false)
            }
            Some(existing) => match self.reuse(&existing, &profile.input_schema) {
                Slot::Same => (existing.key().to_owned(), true),
                Slot::Different => return self.conflict(key, &existing, &profile.input_schema),
                Slot::Unassessed => {
                    return self.omit(Some(key), "comparison-unavailable", COMPARISON, unit);
                }
            },
        };
        let binding = object(BTreeMap::from([
            ("operation", text(&realized)?),
            ("source", text(self.source)?),
            ("data", Json::exact(&unit.binding)),
        ]))?;
        self.bindings.insert(key.to_owned(), binding);
        let mut entry = BTreeMap::from([("binding", text(key)?), ("operation", text(&realized)?)]);
        if reused {
            entry.insert("reused", Json::boolean(true));
        }
        if profile.schema_loss() {
            let loss = Json::serde(&serde_json_compat::json!({
                "reasonCode": crate::qualified("schema-contract-not-projected"),
                "message": LOSSY
            }));
            entry.insert("lossy", array(vec![loss])?);
        }
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.added.push(entry);
        Ok(())
    }
    /// Whether the offered operation, with the native request as input and no output,
    /// equals the existing one it would realize.
    fn reuse(&self, existing: &openbindings::Operation, input: &JsonValue) -> Slot {
        let offered = SchemaInput::new(input.clone(), input.clone());
        let existing_input = existing.input().map(|s| self.original.schema(s.json()));
        let existing_output = existing.output().map(|s| self.original.schema(s.json()));
        match (
            self.slot(Some(&offered), existing_input.as_ref()),
            self.slot(None, existing_output.as_ref()),
        ) {
            (Slot::Same, Slot::Same) => Slot::Same,
            (Slot::Unassessed, _) | (_, Slot::Unassessed) => Slot::Unassessed,
            _ => Slot::Different,
        }
    }
    fn conflict(
        &mut self,
        key: &str,
        existing: &openbindings::Operation,
        input: &JsonValue,
    ) -> Result<(), Error> {
        self.room(input.text().len())?;
        let entry = BTreeMap::from([
            ("status", text("conflict")?),
            ("reasonCode", text(&crate::qualified("operation-conflict"))?),
            ("message", text(CONFLICT)?),
            ("item", text(&format!("operations/{key}"))?),
            ("existing", text(&format!("operations/{}", existing.key()))?),
            (
                "offered",
                object(BTreeMap::from([("input", Json::exact(input))]))?,
            ),
        ]);
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.omitted.push(entry);
        Ok(())
    }
    /// An implementation-unsupported omission of one target.
    fn omit(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
    ) -> Result<(), Error> {
        let mut entry = BTreeMap::from([
            ("status", text("implementation-unsupported")?),
            ("reasonCode", text(&crate::qualified(reason))?),
            ("message", text(message)?),
            (
                "details",
                object(BTreeMap::from([("target", text(&unit.source_ref)?)]))?,
            ),
        ]);
        if let Some(key) = key {
            entry.insert("item", text(&format!("operations/{key}"))?);
            if let Some(existing) = self.interface.resolve_operation(key) {
                entry.insert("existing", text(&format!("operations/{}", existing.key()))?);
            }
        }
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.omitted.push(entry);
        Ok(())
    }

    fn finish(mut self, limit: usize) -> Result<PullResult, Error> {
        let mut additions = BTreeMap::new();
        if !self.operations.is_empty() {
            additions.insert("operations", map(&self.operations)?);
        }
        if !self.bindings.is_empty() {
            additions.insert("bindings", map(&self.bindings)?);
        }
        let additions = object(additions)?;
        if additions.0.len() > limit {
            return Err(Error::new(ErrorKind::Limit, "pull-result-limit"));
        }
        let exhaustive = self.prepared.complete();
        let limitation = if exhaustive {
            None
        } else {
            let limitation = limitation(self.prepared)?;
            self.charge(&limitation)?;
            Some(limitation)
        };
        let mut report = BTreeMap::from([
            ("exhaustive", Json::boolean(exhaustive)),
            ("added", array(self.added)?),
            ("existing", array(self.existing)?),
            ("omitted", array(self.omitted)?),
        ]);
        if let Some(limitation) = limitation {
            report.insert("limitation", limitation);
        }
        let result = object(BTreeMap::from([
            ("additions", additions),
            ("report", object(report)?),
        ]))?;
        // The only parse of the result; every part above was encoded once.
        JsonValue::parse(result.0)
            .ok()
            .and_then(|result| PullResult::from_json(result).ok())
            .ok_or_else(|| Error::new(ErrorKind::Limit, "result-limit"))
    }
}

/// Why the report is not exhaustive, naming the resources that would establish more.
fn limitation(prepared: &analysis::Prepared) -> Result<Json, Error> {
    let resources: Vec<_> = prepared
        .document
        .graph_issues()
        .filter_map(|d| {
            d.resource_need()
                .and_then(|r| r.requested_uri())
                .map(str::to_owned)
        })
        .collect();
    Ok(Json::serde(&serde_json_compat::json!({
        "code": crate::qualified("inventory-incomplete"),
        "message": INVENTORY,
        "details": {"inventory": {"requiredResources": resources}}
    })))
}
fn unmatched(reason: &str, message: &str) -> Result<BTreeMap<&'static str, Json>, Error> {
    labelled("unmatched", reason, message)
}
fn unassessed(reason: &str, message: &str) -> Result<BTreeMap<&'static str, Json>, Error> {
    labelled("unassessed", reason, message)
}
fn labelled(
    status: &str,
    reason: &str,
    message: &str,
) -> Result<BTreeMap<&'static str, Json>, Error> {
    Ok(BTreeMap::from([
        ("status", text(status)?),
        ("reasonCode", text(&crate::qualified(reason))?),
        ("message", text(message)?),
    ]))
}
fn limit<E>(_: E) -> Error {
    Error::new(ErrorKind::Limit, "result-limit")
}
/// The operation a pull offers for a target: the Operation Object's documentation and
/// the native request as its input schema. No output schema is projected.
fn operation(metadata: &analysis::Metadata, profile: &analysis::Profile) -> Result<Json, Error> {
    let mut fields = BTreeMap::new();
    if let Some(description) = &metadata.description {
        fields.insert("description", text(description)?);
    }
    if metadata.deprecated == Some(true) {
        fields.insert("deprecated", Json::boolean(true));
    }
    if let Some(tags) = &metadata.tags {
        fields.insert(
            "tags",
            array(tags.iter().map(|t| text(t)).collect::<Result<_, _>>()?)?,
        );
    }
    fields.insert("input", Json::exact(&profile.input_schema));
    object(fields)
}

/// The exact JSON text of one part of a pull result. Parts are encoded once and composed
/// by copying text, so the result is parsed once, when the pull finishes; composing
/// [`JsonValue`]s would re-parse every nested part at each level.
struct Json(String);
impl Json {
    /// A value's own exact text.
    fn exact(value: &JsonValue) -> Self {
        Self(value.text().to_owned())
    }
    fn boolean(value: bool) -> Self {
        Self(if value { "true" } else { "false" }.to_owned())
    }
    fn serde(value: &serde_json_compat::Value) -> Self {
        Self(value.to_string())
    }
}
/// A string, spelled as [`JsonValue::string`] spells it.
fn text(value: &str) -> Result<Json, Error> {
    serde_json_compat::to_string(value).map(Json).map_err(limit)
}
/// An object of the given members, in key order.
fn object(fields: BTreeMap<&str, Json>) -> Result<Json, Error> {
    members(fields.iter().map(|(k, v)| (*k, v)))
}
fn map(entries: &BTreeMap<String, Json>) -> Result<Json, Error> {
    members(entries.iter().map(|(k, v)| (k.as_str(), v)))
}
fn members<'v>(fields: impl Iterator<Item = (&'v str, &'v Json)>) -> Result<Json, Error> {
    let mut out = String::from("{");
    for (index, (name, value)) in fields.enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&text(name)?.0);
        out.push(':');
        out.push_str(&value.0);
    }
    out.push('}');
    Ok(Json(out))
}
fn array(values: Vec<Json>) -> Result<Json, Error> {
    let mut out = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&value.0);
    }
    out.push(']');
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn bindings_of_one_operation_and_target_are_compared_once() {
        const BINDINGS: usize = 40;
        let source = serde_json_compat::json!({"document": serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Repeated", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"get": {
                "parameters": [{"name": "q", "in": "query", "schema": {"type": "string"}}],
                "responses": {"204": {"description": "empty"}}
            }}}
        }).to_string()});
        let bindings: serde_json_compat::Map<String, serde_json_compat::Value> = (0..BINDINGS)
            .map(|n| {
                (
                    format!("b{n}"),
                    serde_json_compat::json!({"operation": "op", "source": "api",
                        "data": {"path": "/items", "method": "get"}}),
                )
            })
            .collect();
        let document = serde_json_compat::json!({
            "openbindings": "0.2.0",
            "operations": {"op": {}},
            "sources": {"api": {"kind": crate::KIND_31, "data": source}},
            "bindings": bindings
        });
        let document = openbindings::Document::parse(document.to_string())
            .unwrap()
            .validate()
            .unwrap()
            .conformant()
            .unwrap();
        let provider = OpenApi::default();
        let result = provider
            .pull(
                &PullRequest::new(document, "api"),
                &CancellationToken::new(),
            )
            .unwrap();
        let report =
            serde_json_compat::from_str::<serde_json_compat::Value>(result.value().value().text())
                .unwrap();
        let existing = report["report"]["existing"].as_array().unwrap();
        assert_eq!(existing.len(), BINDINGS);
        assert!(existing.iter().all(|entry| entry["status"] == "stale"));
        // Every binding realizes the same operation at the same target: one comparison.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 1);
    }
}
