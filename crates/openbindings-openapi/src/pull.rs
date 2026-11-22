//! Source pull: what one source of either kind offers, as additions and a report against
//! the original document.
//!
//! Each operation this implementation can represent is offered as an operation and a
//! binding whose key is the operation's generated key (see [`crate::naming`]). The
//! offered operation carries the Operation Object's documentation and the native request
//! as its input schema; no output schema is projected. Existing bindings of the source
//! are matched to targets by their `{path, method}` data, never by position.
use crate::{Error, ErrorKind, OpenApi, analysis, check};
use openbindings::{ConformantDocument, JsonValue, WorkControl};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonLimits, ReferenceContext, SchemaInput,
    identical_with_references_and_control,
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
    fn pull(&self, request: &PullRequest, control: &dyn WorkControl) -> Result<PullResult, Error> {
        let interface = request.interface();
        let source = interface
            .source(request.source())
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing-source"))?;
        let prepared = self.prepare(source.kind(), source.data().as_ref(), control)?;
        let mut pull = Pull::new(interface, request.source(), &prepared, control);
        let existing = pull.existing();
        let bound: BTreeSet<usize> = existing.iter().filter_map(|(_, b)| b.target()).collect();
        for (index, unit) in prepared.units.iter().enumerate() {
            check(control)?;
            if !bound.contains(&index) {
                pull.offer(unit)?;
            }
        }
        // Existing entries are judged once every added binding is accounted for.
        pull.report_existing(&existing)?;
        pull.finish(self.options.result_bytes)
    }
}

/// How an offered schema slot compares with an existing one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Same,
    Different,
    /// The slots differ only behind references the report does not account for, or the
    /// comparison could not finish.
    Unassessed,
}

/// What one existing binding of the pulled source binds.
enum Bound<'p> {
    /// Its data is not this kind's target form.
    Unrecognized,
    /// A target form naming no operation the source enumerates.
    Absent,
    /// A target with value adaptation members this implementation does not evaluate.
    Adapted(usize),
    /// A target with members the kinds do not define, which this implementation refuses.
    Undefined(usize),
    /// Exactly the target form for this operation.
    Target(usize, &'p analysis::Unit),
}
impl Bound<'_> {
    /// The enumerated target the binding binds, if any.
    fn target(&self) -> Option<usize> {
        match self {
            Self::Unrecognized | Self::Absent => None,
            Self::Adapted(index) | Self::Undefined(index) | Self::Target(index, _) => Some(*index),
        }
    }
}

struct Pull<'a> {
    interface: &'a ConformantDocument,
    source: &'a str,
    prepared: &'a analysis::Prepared,
    control: &'a dyn WorkControl,
    /// The original document, for comparing its schemas under the reference rule.
    original: ComparisonContext,
    /// Keys of the existing operations whose input and output the report accounts for: those
    /// a recognized existing binding or an added binding realizes. With the operations the
    /// additions hold, these are what [`Self::accounts`] counts. Offered schemas carry no
    /// references, and a comparison keeps a reference as a leaf only when the same spelling
    /// sits at the same place on both sides, so no accounted slot changes a comparison made
    /// here; the set growing as offers are decided cannot make one decision depend on
    /// another.
    accounted: BTreeSet<String>,
    /// Each enumerated target's index by its binding data's path and lowercase method, so
    /// matching existing bindings stays linear in the bindings.
    targets: BTreeMap<(&'a str, &'a str), usize>,
    operations: BTreeMap<String, Json>,
    bindings: BTreeMap<String, Json>,
    added: Vec<Json>,
    existing: Vec<Json>,
    omitted: Vec<Json>,
}
impl<'a> Pull<'a> {
    fn new(
        interface: &'a ConformantDocument,
        source: &'a str,
        prepared: &'a analysis::Prepared,
        control: &'a dyn WorkControl,
    ) -> Self {
        Self {
            interface,
            source,
            prepared,
            control,
            original: ComparisonContext::new(interface.document().value().clone()),
            accounted: BTreeSet::new(),
            targets: targets(prepared),
            operations: BTreeMap::new(),
            bindings: BTreeMap::new(),
            added: Vec::new(),
            existing: Vec::new(),
            omitted: Vec::new(),
        }
    }

    /// Every binding of the pulled source with what it binds, accounting for the operations
    /// of those that name an enumerated target.
    fn existing(&mut self) -> Vec<(openbindings::Binding, Bound<'a>)> {
        let bindings: Vec<_> = self
            .interface
            .bindings()
            .into_iter()
            .flatten()
            .filter(|b| b.source_key() == self.source)
            .map(|b| {
                let bound = self.bound(&b);
                (b, bound)
            })
            .collect();
        for (binding, bound) in &bindings {
            if bound.target().is_some() {
                self.account(binding.operation_key());
            }
        }
        bindings
    }
    /// Account for the input and output of the existing operation under `key`.
    fn account(&mut self, key: &str) {
        self.accounted.insert(key.to_owned());
    }
    /// Whether a same-document reference spells the whole input or output of an operation
    /// the report accounts for: one an accounted binding realizes or the additions hold.
    fn accounts(&self, spelling: &str) -> bool {
        slot_key(spelling)
            .is_some_and(|key| self.accounted.contains(&key) || self.operations.contains_key(&key))
    }
    /// Report every binding of the pulled source.
    fn report_existing(
        &mut self,
        bindings: &[(openbindings::Binding, Bound<'a>)],
    ) -> Result<(), Error> {
        for (binding, bound) in bindings {
            check(self.control)?;
            let mut entry = match bound {
                Bound::Unrecognized => unmatched(
                    "binding-data-unrecognized",
                    "The binding's data is not a target of this kind.",
                )?,
                Bound::Absent => unmatched(
                    "target-absent",
                    "The source has no operation at the binding's path and method.",
                )?,
                Bound::Adapted(_) => unassessed(
                    "adaptation-unimplemented",
                    "The binding carries value adaptation, which this implementation does not evaluate.",
                )?,
                Bound::Undefined(_) => unassessed(
                    "undefined-member",
                    "The binding's data has members the kinds do not define, which this implementation does not accept.",
                )?,
                Bound::Target(_, unit) => self.judge(&binding.operation(), unit)?,
            };
            entry.insert("binding", text(binding.key())?);
            self.existing.push(object(entry)?);
        }
        Ok(())
    }

    fn bound(&self, binding: &openbindings::Binding) -> Bound<'a> {
        let Some(data) = binding.data() else {
            return Bound::Unrecognized;
        };
        let target = |name| data.get(name).and_then(|v| v.as_str());
        let (Some(path), Some(method)) = (target("path"), target("method")) else {
            return Bound::Unrecognized;
        };
        let Some(&index) = self.targets.get(&(path, method)) else {
            return Bound::Absent;
        };
        let only = |members: &[&str]| analysis::object(data.view(), members).is_ok();
        if only(&["path", "method"]) {
            Bound::Target(index, &self.prepared.units[index])
        } else if only(&["path", "method", "input", "output", "failure"]) {
            Bound::Adapted(index)
        } else {
            Bound::Undefined(index)
        }
    }

    /// Compare an existing operation a target's binding realizes with what the source
    /// offers for that target.
    fn judge(
        &self,
        operation: &openbindings::Operation,
        unit: &analysis::Unit,
    ) -> Result<BTreeMap<&'static str, Json>, Error> {
        let profile = match &unit.profile {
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
        match self.input(operation, &profile.input_schema) {
            Slot::Same => Ok(BTreeMap::from([("status", text("current")?)])),
            Slot::Unassessed => unassessed("comparison-unavailable", COMPARISON),
            // A projection that leaves out source constraints cannot judge an author's
            // input that differs from it.
            Slot::Different if profile.input_loss => unassessed(
                "schema-contract-not-projected",
                "The operation's input differs from the native request this implementation projects, which does not carry every source constraint.",
            ),
            Slot::Different => {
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
    fn slot(&self, offered: Option<&SchemaInput>, existing: Option<&SchemaInput>) -> Slot {
        let limits = ComparisonLimits::default();
        let accounted = |context: ReferenceContext<'_>| {
            context.base().is_none() && self.accounts(context.spelling())
        };
        let compare = |accounted: &dyn Fn(ReferenceContext<'_>) -> bool| {
            identical_with_references_and_control(
                offered,
                existing,
                accounted,
                &limits,
                self.control,
            )
        };
        match (compare(&accounted), compare(&|_| true)) {
            (Ok(true), _) => Slot::Same,
            (Ok(false), Ok(false)) => Slot::Different,
            _ => Slot::Unassessed,
        }
    }

    /// Offer one target no existing binding of the source binds.
    fn offer(&mut self, unit: &analysis::Unit) -> Result<(), Error> {
        let (profile, key) = match (&unit.profile, &unit.key) {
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
                Slot::Same => {
                    self.account(existing.key());
                    (existing.key().to_owned(), true)
                }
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
        self.added.push(object(entry)?);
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
        self.omitted.push(object(entry)?);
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
        self.omitted.push(object(entry)?);
        Ok(())
    }

    fn finish(self, limit: usize) -> Result<PullResult, Error> {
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
        let mut report = BTreeMap::from([
            ("exhaustive", Json::boolean(exhaustive)),
            ("added", array(self.added)?),
            ("existing", array(self.existing)?),
            ("omitted", array(self.omitted)?),
        ]);
        if !exhaustive {
            report.insert("limitation", limitation(self.prepared)?);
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

/// Each target's index by the path and method of the binding data that names it.
fn targets(prepared: &analysis::Prepared) -> BTreeMap<(&str, &str), usize> {
    prepared
        .units
        .iter()
        .enumerate()
        .filter_map(|(index, unit)| {
            let member = |name| unit.binding.get(name).and_then(|v| v.as_str());
            Some(((member("path")?, member("method")?), index))
        })
        .collect()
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
/// The operation key of a same-document reference to an operation's whole input or
/// output, `#/operations/<key>/input` or `/output` with the key as one pointer token.
fn slot_key(spelling: &str) -> Option<String> {
    let (token, slot) = spelling.strip_prefix("#/operations/")?.rsplit_once('/')?;
    (matches!(slot, "input" | "output") && !token.contains('/'))
        .then(|| token.replace("~1", "/").replace("~0", "~"))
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
    use super::slot_key;
    #[test]
    fn only_a_whole_operation_slot_names_an_operation() {
        assert_eq!(slot_key("#/operations/get/input").as_deref(), Some("get"));
        assert_eq!(
            slot_key("#/operations/a~1b~0c/output").as_deref(),
            Some("a/b~c")
        );
        assert_eq!(slot_key("#/operations/~01/input").as_deref(), Some("~1"));
        for spelling in [
            "#/operations/get/input/properties/x",
            "#/operations/get/examples",
            "#/operations/get",
            "#/schemas/get",
            "https://elsewhere.test/#/operations/get/input",
        ] {
            assert_eq!(slot_key(spelling), None, "{spelling}");
        }
    }
}
