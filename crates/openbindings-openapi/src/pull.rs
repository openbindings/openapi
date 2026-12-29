//! Source pull: what one source of either kind offers, as additions and a report against
//! the original document.
//!
//! Each target this implementation can represent is offered as a natural operation (see
//! [`crate::projection`]), a binding under `<operationKey>.<sourceKey>` whose member map
//! runs it with no evaluator, and the schemas they refer to. Existing bindings of the source
//! are matched by path and method, including renamed template parameters, then by an operationId move, and judged side
//! by side: a side pull would write is current or stale. An author's member map is judged
//! through itself ([`through`]): pull proposes for it what the wire now requires, and the
//! operation input that map gives the target now.
mod contracts;
mod discriminator;
mod generated;
mod promoted;
mod receiver_report;
mod renames;
mod targets;
mod through;

use crate::{
    Error, ErrorKind, OpenApi, analysis,
    binding::{
        BindingData, FILE_NAMES, FORM_DATA, MediaChoice, PART_HEADERS, QUERY_ENCODED,
        QUERY_PART_MEDIA, Slot, part_choice, part_entries, rest_form,
    },
    check,
    projection::{self, J, LOCATIONS, PAYLOAD_MEMBER, Projection, Projector, Relocated},
};
use crate::{Message, Remedy, reason};
use contracts::operation_slot;
use openbindings::{ConformantDocument, JsonKind, JsonRef, JsonValue, WorkControl};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonLimits, Direction, ReferenceContext, SchemaInput,
    Verdict as Compatibility, compare_with_control, identical_with_control,
    identical_with_references_and_control,
};
use openbindings_source_pull::{
    CancellationToken, PullFailure, PullOutcome, PullRequest, PullResult, SourcePuller,
};
use std::{
    borrow::Cow,
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet},
    future::{Ready, ready},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

/// The reason a target is excluded when its request body declares only `multipart/*` types
/// other than `multipart/form-data`, which the kinds exclude (OA31-132).
pub(crate) const MEDIA_EXCLUDED: &str = "request-media-excluded";
const FORM_NON_OBJECT: &str = "form-body-non-object";
const FORM_NON_ARRAY: &str = "form-body-non-array";
/// The reason for a form body whose schema admits no value the form is written from.
pub(crate) fn form_value(list: bool) -> &'static str {
    if list {
        FORM_NON_ARRAY
    } else {
        FORM_NON_OBJECT
    }
}
/// That reason for the media a binding chooses, what a report says, and the next step.
pub(crate) type FormChoice = (&'static str, Message, Remedy);
/// The reason a target is not offered when its required request body declares a key that is
/// not a media type, carries `boundary`, holds CR or LF or repeats another, which makes the
/// body unusable (OA31-035).
pub(crate) const MEDIA_UNUSABLE: &str = "request-media-unusable";
/// Unsupported dialects and invalid declaration sites require different remedies.
pub(crate) const UNSUPPORTED_DIALECT: &str = "request-body-dialect-unsupported";
pub(crate) const BODY_DIALECT: &str = "request-body-dialect-unusable";
pub(crate) const FORM_SCHEMA: &str = "form-property-schema-unusable";
pub(crate) const FORM_ENCODING: &str = "form-encoding-declaration-unusable";
pub(crate) const FORM_DECLARATION: &str = "form-schema-declaration-unusable";
/// The reason a target is not offered when every key of its required request body is text
/// in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-074).
pub(crate) const CHARSET_UNSENDABLE: &str = "request-charset-unsendable";
/// The reasons a target is not offered when its required form body is one a kind rule
/// makes unusable: an Encoding Object's `contentType` (OA31-078), or a required member whose
/// part declares a content coding (OA31-084, OA30-019 under the 3.0 kind).
pub(crate) const FORM_CONTENT_TYPE: &str = "form-content-type-unusable";
pub(crate) const FORM_PART: &str = "form-part-unsendable";
/// The reason of a form body a kind rule makes unusable, by the rule ([`crate::form::defect`]).
pub(crate) fn form_reason(rule: &str) -> &'static str {
    match rule {
        "OA31-079" => BODY_DIALECT,
        "OA31-023" => FORM_ENCODING,
        "OA31-078" => FORM_CONTENT_TYPE,
        _ => FORM_PART,
    }
}
const CALLER_BASE_URL: &str = " Context server.baseUrl sets another.";
const KEY_UNRESOLVED: &str = "No generated operation key is unique for this target";
const UNSPLIT_INPUT: &str = "The operation's input is not a plain object schema of type, properties, required and additionalProperties, so pull cannot tell which part of it concerns the members the binding's map takes. The input differs from what the map gives this target.";
const COMPARISON: &str =
    "The operation's schemas could not be compared with what the source offers.";
const CONFLICT: &str =
    "The document already identifies an operation by this key, with other schemas.";
const SCHEMA_CONFLICT: &str =
    "The operation needs a schema the document already holds under this key with another shape.";
const STALE: &str = "The binding or its operation differs from what the source now describes.";
/// What a report says of an author's member map naming a slot pull does not project.
const NOT_ASSESSED: &str = "Pull leaves the operation's input unjudged, because the binding's member map names a slot it does not project.";
const INPUT_NOT_PROJECTED: &str = "The operation's input differs from what pull projects, which leaves out some source constraints.";
const OUTPUT_NOT_PROJECTED: &str = "The operation's output differs from what pull projects, which leaves out some source constraints.";
const FAILURE: &str = "Pull cannot judge whether the operation's output accepts the values of the binding's failure map. Review the failure mapping against the operation output.";
const EXPRESSION: &str = "Pull leaves this binding unjudged, because it adapts with a JSONata expression and pull cannot tell what one takes or gives. Review the expression against the operation and service contracts.";
const INVENTORY: &str = "The supplied resources do not establish every operation of the source";
/// The reason a binding that reads a sequence record by record keeps its authored output:
/// pull cannot show that writing the record's schema there widens nothing.
const RECORDS_INDETERMINATE: &str = "sequence-record-output-indeterminate";
const RECORDS_KEPT: &str = "Pull keeps the authored output and proposes none in its place.";

impl<T> SourcePuller for OpenApi<T> {
    type Error = Error;
    type Pull<'a>
        = Ready<Result<PullOutcome, PullFailure<Error>>>
    where
        Self: 'a;
    fn handle_pull_source(
        &self,
        request: PullRequest,
        control: CancellationToken,
    ) -> Self::Pull<'_> {
        ready(
            self.pull(&request, &control)
                .map(PullOutcome::Pulled)
                .map_err(|error| {
                    if error.kind() == ErrorKind::Cancelled {
                        PullFailure::Cancelled
                    } else {
                        PullFailure::Operational(error)
                    }
                }),
        )
    }
}

impl<T> OpenApi<T> {
    fn pull(
        &self,
        request: &PullRequest,
        control: &CancellationToken,
    ) -> Result<PullResult, Error> {
        check(control)?;
        // The SDK admits nonempty exact strings. The puller checks the OpenBindings name
        // grammar before projecting anything, including strings with unpaired surrogates.
        let key_prefix = request
            .key_prefix()
            .map(|prefix| {
                prefix
                    .as_str()
                    .filter(|prefix| crate::naming::portable(prefix))
                    .ok_or_else(|| Error {
                        message: Some(
                            "keyPrefix must follow the generator naming convention.".into(),
                        ),
                        ..Error::new(
                            ErrorKind::InvalidInput,
                            "key-prefix-invalid",
                            crate::Remedy::source_data("/keyPrefix").stated(),
                        )
                    })
            })
            .transpose()?
            .unwrap_or_default();
        let interface = request.interface();
        // A direct handle_pull_source call bypasses the checked SDK boundary.
        // This provider can propose changes only at authored entries. Check
        // their physical slots, never $refs in schemas or OpenAPI source data.
        let mut track_selection = false;
        for name in ["operations", "bindings", "sources"] {
            if let Some(entries) = interface.value().get(name).and_then(|map| map.members()) {
                for entry in entries {
                    check(control)?;
                    if name == "bindings"
                        && !track_selection
                        && entry
                            .value
                            .get("source")
                            .is_some_and(|s| s.as_str().as_deref() == Some(request.source()))
                        && entry
                            .value
                            .get("data")
                            .and_then(|v| v.get("failure"))
                            .is_some_and(|v| v.elements().is_some_and(|e| e.len() > 0))
                    {
                        track_selection = true;
                    }
                    if entry.value.get("$ref").is_some() {
                        return Err(Error::new(
                            ErrorKind::Unsupported,
                            "native-reference-pull",
                            Remedy::implementation("pull with native references"),
                        ));
                    }
                }
            }
        }
        let source = interface.source(request.source()).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "missing-source",
                crate::Remedy::source_data("/source"),
            )
        })?;
        let prepared = self.prepare(&source.kind(), source.data().as_ref(), control)?;
        let (cancellation, relay) = crate::relay(control);
        let mut projector = Projector::new(
            &prepared,
            control,
            &cancellation,
            self.options.result_bytes,
            &self.options.limits,
        )
        .with_key_prefix(&key_prefix);
        if track_selection {
            projector.selection_left = self.options.result_bytes;
        }
        let mut projections = Vec::with_capacity(prepared.units.len());
        let mut selected_facts = BTreeMap::new();
        for (index, unit) in prepared.units.iter().enumerate() {
            check(control)?;
            projections.push(match unit.pull_profile() {
                Ok(profile) => {
                    let projection = projector.project(unit, profile, None, None)?;
                    if let Some(facts) = projector.response_facts.take().filter(|v| !v.is_empty()) {
                        selected_facts.insert(index, facts);
                    }
                    #[cfg(test)]
                    self.projections
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Some(projection)
                }
                Err(_) => None,
            });
        }
        projector.selection_left = 0;
        let matches =
            targets::match_bindings(request, &key_prefix, &prepared, &projections, control)?;
        // Bindings of a matched target can select different request and response representations.
        let mut binding_projections = BTreeMap::new();
        let mut selections = BTreeMap::new();
        let mut renamed_parts = BTreeMap::new();
        for (binding, target) in &matches.bindings {
            check(control)?;
            let targets::Bound::Target(index, _) = target else {
                continue;
            };
            let unit = &prepared.units[*index];
            let Some(raw) = binding.data().filter(|v| {
                CHOICES.iter().any(|name| v.get(name).is_some())
                    || projections[*index]
                        .as_ref()
                        .and_then(|p| p.as_ref().ok())
                        .is_some_and(|p| p.data.get("arrayFormat").is_some())
            }) else {
                continue;
            };
            let Ok(profile) = unit.pull_profile() else {
                continue;
            };
            let repaired = rename_part(&mut projector, binding, &raw, unit, profile)?;
            let renamed = repaired.is_some();
            let raw = if let Some(repaired) = repaired {
                renamed_parts
                    .entry(binding.key().to_owned())
                    .or_insert(repaired)
            } else {
                &raw
            };
            let Ok(Some(mut data)) = BindingData::mapped(raw.view()) else {
                continue;
            };
            let default = projections[*index].as_ref().and_then(|p| p.as_ref().ok());
            let body = renamed
                || projects_authored_body(&mut data, profile, default)
                || chooses_range_query(&data, profile)
                || data.array_format.map(|a| a.text())
                    != default
                        .and_then(|p| p.data.get("arrayFormat"))
                        .map(|a| a.text());
            let response = data.response_media.as_ref().filter(|choice| {
                let written = default
                    .and_then(|p| p.data.get("responseMedia"))
                    .and_then(|m| m.as_str());
                written.as_deref() != Some(choice.canonical().as_str())
                    && !default.is_some_and(|p| p.shared_response)
                    && profile.responses.matches_success_content(choice)
            });
            if !body && response.is_none() {
                continue;
            }
            let request = body.then_some(&data);
            let selection = (
                *index,
                request.map(|b| {
                    (
                        b.media.as_deref().map(str::to_owned),
                        b.part_media.map(|p| p.text().into_owned()),
                        b.query_part_media.map(|p| p.text().into_owned()),
                        b.array_format.map(|p| p.text().into_owned()),
                    )
                }),
                response.map(crate::media::Media::canonical),
            );
            let variant = if let Some(&variant) = selections.get(&selection) {
                variant
            } else {
                let projected = projector.project(unit, profile, request, response)?;
                if projected
                    .as_ref()
                    .is_err_and(|reason| reason.message.is_none())
                    && data.part_media.is_none()
                {
                    continue;
                }
                let variant = projections.len();
                projections.push(Some(projected));
                selections.insert(selection, variant);
                variant
            };
            binding_projections.insert(binding.key().to_owned(), variant);
        }
        let relocated = std::mem::take(&mut projector.relocated);
        let source_names = if matches
            .bindings
            .iter()
            .any(|(_, target)| matches!(target, targets::Bound::Target(..)))
        {
            projector.take_schema_names(interface.document().value().view().get("schemas"))?
        } else {
            BTreeSet::new()
        };
        drop(projector);
        drop(relay);
        let mut pull = Pull::new(
            request,
            &key_prefix,
            &prepared,
            control,
            &self.options,
            projections,
            relocated,
        )?;
        if !matches.bindings.is_empty() {
            pull =
                pull.retain_schema_names(&source_names, &matches.bindings, &binding_projections)?;
        }
        pull.source_names = source_names;
        // Judge the matched bindings first. Their references can establish names for
        // additions. Unmatched bindings can then compare against the additions.
        let order: Vec<_> = matches
            .bindings
            .iter()
            .map(|(_, target)| matches!(target, targets::Bound::Target(..)))
            .collect();
        let (matched, unmatched): (Vec<_>, Vec<_>) = matches
            .bindings
            .into_iter()
            .partition(|(_, target)| matches!(target, targets::Bound::Target(..)));
        let (schemas, additions) = loop {
            pull.collect_direct_pairs(&matched, &binding_projections, &renamed_parts)?;
            pull.account_existing(matched.clone(), &binding_projections, &renamed_parts)?;
            pull.round.names = if matches.bound.len() < prepared.units.len() {
                pull.schema_correspondences()?.names()
            } else {
                BTreeMap::new()
            };
            for index in 0..prepared.units.len() {
                check(control)?;
                if !matches.bound.contains(&index) {
                    let omitted = pull.round.omitted.len();
                    pull.offer(index, &unmatched)?;
                    if !unmatched.is_empty()
                        && pull.round.omitted.len() > omitted
                        && matches!(pull.projections[index], Some(Ok(_)))
                        && let Some(key) = prepared.units[index].key.as_deref()
                    {
                        pull.round
                            .omitted_operations
                            .insert(format!("{key_prefix}{key}"), index);
                    }
                }
            }
            let matched_rows = std::mem::take(&mut pull.round.existing);
            pull.account_existing(unmatched.clone(), &binding_projections, &renamed_parts)?;
            let mut matched_rows = matched_rows.into_iter();
            let mut unmatched_rows = std::mem::take(&mut pull.round.existing).into_iter();
            pull.round.existing = order
                .iter()
                .copied()
                .map(|was_matched| {
                    if was_matched {
                        matched_rows.next().unwrap()
                    } else {
                        unmatched_rows.next().unwrap()
                    }
                })
                .collect();
            pull.guard_binding_edits()?;
            let correspondences = pull.schema_correspondences()?;
            let disputed = correspondences.disputed_aliases();
            if !disputed.is_empty() {
                pull.disputed.extend(disputed);
                pull = pull.with_protected_names(BTreeMap::new())?;
                continue;
            }
            let schemas = pull.schema_entries(&correspondences)?;
            let before = pull.unassessed_readers.len();
            let mut affected_operations = BTreeSet::new();
            let conflicts = pull.schema_name_conflicts(
                &schemas,
                &matched,
                &unmatched,
                &binding_projections,
                &mut affected_operations,
            )?;
            if !conflicts.is_empty() || pull.unassessed_readers.len() != before {
                pull.changed_sites.clear();
                pull = pull.with_protected_names(conflicts)?;
                continue;
            }
            let additions = pull.added_schemas()?;
            if !pull.find_changes_behind_refs(&schemas, &additions, &affected_operations)? {
                break (schemas, additions);
            }
            pull = pull.with_protected_names(BTreeMap::new())?;
        };
        // Response evidence must not change what pull projects or protects.
        // The final rows now include any shared-contract refusals.
        if track_selection && prepared.kind != crate::Kind::Swagger20 {
            pull.report_selected_failures(&order, &matched, &selected_facts)?;
        }
        #[cfg(test)]
        self.comparisons
            .fetch_add(pull.compared.get(), std::sync::atomic::Ordering::Relaxed);
        pull.finish(schemas, additions, self.options.result_bytes)
    }
}

/// Try the lost choice under each new member's declared range. Compare the input
/// that choice actually produces with the held property before carrying its name.
fn rename_part(
    projector: &mut Projector<'_>,
    binding: &openbindings::Binding,
    raw: &JsonValue,
    unit: &analysis::Unit,
    profile: &analysis::Profile,
) -> Result<Option<JsonValue>, Error> {
    let Some(parts) = raw.get("partMedia") else {
        return Ok(None);
    };
    let Ok(Some(data)) = BindingData::mapped(raw.view()) else {
        return Ok(None);
    };
    let Some(body) = &profile.body else {
        return Ok(None);
    };
    let Some((_, form)) = body.elect(data.media.as_deref()) else {
        return Ok(None);
    };
    let Some(new) = form.schema.and_then(|s| s.get("properties")) else {
        return Ok(None);
    };
    let input = binding.operation().input().map(|s| s.json());
    let Some(old) = input.as_ref().and_then(|s| {
        let member = match data.input {
            None => Cow::Borrowed("body"),
            Some(map) => match Slot::read(map.get("body")?, true)? {
                Slot::Member(name) => name,
                _ => return None,
            },
        };
        s.get("properties")?.get(&member)?.get("properties")
    }) else {
        return Ok(None);
    };
    let mut gone = part_entries(Some(parts))
        .filter(|(name, _)| old.get(name).is_some() && new.get(name).is_none());
    let Some((previous, choice)) = gone.next() else {
        return Ok(None);
    };
    if gone.next().is_some() {
        return Ok(None);
    }
    let held = old.get(&previous).unwrap().to_owned();
    let mut found = None;
    for (name, _) in new.members().into_iter().flatten() {
        if old.get(name).is_some()
            || parts.get(name).is_some()
            || !body.matches_part_media(data.media.as_deref(), name, &choice)
        {
            continue;
        }
        let edited = openbindings::Document::from_json(raw.clone())
            .edit(&[
                openbindings::Edit::remove(&["partMedia", previous.as_ref()]),
                openbindings::Edit::set(
                    &["partMedia", name],
                    parts.get(&previous).unwrap().to_owned(),
                ),
            ])
            .map_err(limit)?;
        let edited = edited.value();
        let trial = BindingData::read(edited.view()).expect("re-keyed concrete media");
        let Ok(projection) = projector.project(unit, profile, Some(&trial), None)? else {
            continue;
        };
        let input = JsonValue::parse_with_limits(&projection.input, crate::admitted_json_limits())
            .map_err(limit)?;
        if projection
            .payload_schema(input.view())
            .and_then(|schema| schema.get("properties")?.get(name))
            .is_some_and(|p| held.semantic_eq(&p.to_owned()) == Some(true))
        {
            if found.is_some() {
                return Ok(None);
            }
            found = Some(edited.clone());
        }
    }
    Ok(found)
}

/// The binding data's members that choose one of several representations.
const CHOICES: [&str; 5] = [
    "media",
    "partMedia",
    QUERY_PART_MEDIA,
    "responseMedia",
    "arrayFormat",
];

/// Whether this binding needs a projection of its selected request representation.
fn projects_authored_body(
    data: &mut BindingData<'_>,
    profile: &analysis::Profile,
    default: Option<&Projection>,
) -> bool {
    let Some(body) = &profile.body else {
        // The author's `media` can settle what kept the form out of the default projection.
        return profile.form.is_some() && data.media.is_some();
    };
    let Some(selected) = body.selection(data.media.as_deref()) else {
        return false;
    };
    if data.media.is_some() && body.non_object_form(selected).is_some() {
        return false;
    }
    let different_media = data.media.is_some()
        && default.is_none_or(|p| {
            let written = p.data.get("media").and_then(|m| m.as_str());
            body.selection(written.as_deref()) != Some(selected)
        });
    if !part_entries(data.part_media)
        .all(|(name, choice)| profile.matches_part_media(data.media.as_deref(), &name, &choice))
    {
        // Use this key's defaults so judgment can repair the unmatched part choices.
        data.part_media = None;
    }
    different_media
        || data
            .part_media
            .is_some_and(|parts| body.chooses_range_part(selected, parts))
}

/// Whether the binding chooses a type for a whole-query member that pull can choose none for.
fn chooses_range_query(data: &BindingData<'_>, profile: &analysis::Profile) -> bool {
    let (Some(parts), Some(query)) = (data.query_part_media, &profile.whole_query) else {
        return false;
    };
    crate::form::chooses_range_part(query.view(), parts, false)
}

/// A comparison's verdict, with the relocated keys it kept as leaves ([`Pull::compare`]).
type Judged = (Verdict, BTreeSet<String>);
/// An entry of the report, without the binding or schema it is for.
/// One entry or notice of a report, its members in key order.
type Row = BTreeMap<&'static str, J>;
/// What could not be judged: the reason, what the report says and the next action.
type Unjudged = (&'static str, String, Remedy);
/// An operation's key, whether its output is compared, and what it is compared with: the
/// target pull generated the side for, or else the text an author's map gave it.
type Slots = (String, bool, Result<usize, String>);

fn slot_key(
    operation: &openbindings::Operation,
    output: bool,
    side: Option<&through::Side>,
) -> Slots {
    let text = || side.map_or_else(String::new, |side| side.value.text().into_owned());
    let side = side.and_then(|side| side.generated).ok_or_else(text);
    (operation.key().to_owned(), output, side)
}

type Memo<K, V> = RefCell<BTreeMap<K, V>>;

/// What `make` gives for `key`, made once.
fn once<K: Ord, V: Clone>(memo: &Memo<K, V>, key: K, make: impl FnOnce() -> V) -> V {
    if let Some(made) = memo.borrow().get(&key) {
        return made.clone();
    }
    let made = make();
    memo.borrow_mut().insert(key, made.clone());
    made
}

/// How an offer compares with a held schema that can spell its references by other names.
struct Compared {
    verdict: Verdict,
    /// The relocated keys the comparison kept as leaves.
    leaves: BTreeSet<String>,
    /// The offer under the document's names, where they differ from the source's.
    renamed: Option<JsonValue>,
    /// Each source name the comparison relies on under another name of the document.
    pairs: BTreeSet<renames::Pair>,
    /// Why references that cannot be paired leave the schemas unjudged.
    uncertain: Option<String>,
}
impl From<Judged> for Compared {
    fn from((verdict, leaves): Judged) -> Self {
        Self {
            verdict,
            leaves,
            renamed: None,
            pairs: BTreeSet::new(),
            uncertain: None,
        }
    }
}
impl Compared {
    /// Equal schemas differ all the same when one `changed` behind their references.
    fn change_behind(&mut self, changed: bool) {
        if changed && self.verdict == Verdict::Same {
            self.verdict = Verdict::Different;
            self.renamed = None;
        }
    }
}

/// How an offered schema compares with an existing one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    Same,
    Different,
    /// The comparison could not finish, as on an unsupported cycle or an unresolved reference.
    Unassessed,
}

/// A proposal's effect on a caller of the operation, least severe first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Change {
    Dangerous,
    Breaking,
}
impl Change {
    fn label(self) -> &'static str {
        match self {
            Self::Dangerous => "dangerous",
            Self::Breaking => "breaking",
        }
    }
}

/// What a pull proposes for one existing binding, side by side.
#[derive(Default)]
struct Proposal {
    /// The cause and remedy when the binding's form media leaves its body unjudged.
    form_choice: Option<FormChoice>,
    data: Option<JsonValue>,
    /// The proposed input and output.
    sides: [Option<JsonValue>; 2],
    remove_output: bool,
    expected: [Option<JsonValue>; 2],
    change: Option<Change>,
    /// What could not be judged, each part once, in the order found: the first reason labels
    /// an unassessed entry, and a stale entry's message names every part.
    unjudged: Vec<Unjudged>,
    /// The relocated keys the entry relies on.
    reached: BTreeSet<String>,
}
impl Proposal {
    fn change(&mut self, change: Change) {
        self.change = self.change.max(Some(change));
    }
    fn unassessed(&mut self, why: Unjudged) {
        if !self.unjudged.iter().any(|(_, said, _)| *said == why.1) {
            self.unjudged.push(why);
        }
    }
    /// What the report says beside `first`: each part left unjudged.
    fn said(&self, first: &str) -> String {
        let mut said = first.to_owned();
        for (_, message, _) in &self.unjudged {
            if message != first {
                said.push(' ');
                said.push_str(message);
            }
        }
        said
    }
}

/// Why a member of a side pull writes is left unjudged while the rest of the side is judged
/// around it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Why {
    /// Its projected schema, or one it reaches, holds one that could not be read.
    Unread,
    /// Pull cannot project a body under the media selected by this binding.
    Media,
    /// The selected form excludes objects. Preserve whether the held input requires its member.
    NonObjectForm {
        required: bool,
    },
    PartMedia,
    /// It is an optional request body pull cannot send under its declared media, which it
    /// does not project.
    Unsent,
}

const ONLY_UNJUDGED_MEMBERS: &str = "only-unjudged-members";

/// How the input an operation declares is judged for a binding.
enum Declared {
    /// Whole.
    Whole,
    /// By the part the binding's member map takes.
    Part(Part),
    /// Whole, though the map takes only some members and what the input says of the others
    /// cannot be told apart. A difference may be about those, so it settles nothing.
    Unsplit,
}

/// The input an operation declares, where a binding's member map takes a part of it.
struct Part {
    /// What the map takes of it, which is what pull judges.
    judged: SchemaInput,
    /// All of it, with the members the map ignores.
    held: JsonValue,
    ignored: BTreeSet<String>,
}

/// What pull would write for one held binding, before it is compared with the operation.
struct Written {
    /// Each side, `None` where there is nothing to compare, or why it stays unjudged.
    input: Result<Option<through::Side>, Unjudged>,
    output: Result<Option<through::Side>, Unjudged>,
    /// Whether the binding adapts the output with a member map, and maps other responses.
    maps_output: bool,
    failure: bool,
    /// Whether the binding's `responseMedia` goes, as every representation projects alike.
    remove_selector: bool,
    proposal: Proposal,
}

/// What a report says of each member a side leaves unjudged, grouped by why.
fn unjudged_notes(
    unjudged: &BTreeMap<String, Why>,
    output: bool,
    form_choice: Option<&FormChoice>,
) -> Vec<Unjudged> {
    let side = if output { "output" } else { "input" };
    let mut notes = Vec::new();
    if let Some((code, message, remedy)) = form_choice
        && let Some((member, _)) = unjudged
            .iter()
            .find(|(_, why)| matches!(why, Why::NonObjectForm { .. }))
    {
        notes.push((
            *code,
            format!("Pull leaves the operation's input member {member} unjudged. {message}"),
            remedy.clone(),
        ));
    }
    for why in [Why::Unread, Why::Media, Why::PartMedia, Why::Unsent] {
        let names: Vec<&str> = unjudged
            .iter()
            .filter(|(_, w)| **w == why)
            .map(|(name, _)| name.as_str())
            .collect();
        let members = match names.as_slice() {
            [] => continue,
            [one] => format!("member {one}"),
            [first @ .., last] => format!("members {} and {last}", first.join(", ")),
        };
        let (reason, cause) = match why {
            Why::Unread => (
                "schema-contract-not-projected",
                "it leaves out some source constraints",
            ),
            Why::Media => (
                "input-map-not-assessed",
                "it cannot project a body under the binding's media",
            ),
            Why::PartMedia => (
                "input-map-not-assessed",
                "the binding's partMedia changes the body",
            ),
            Why::Unsent => (
                "input-map-not-assessed",
                "it cannot send the optional request body",
            ),
            Why::NonObjectForm { .. } => unreachable!("the form body has its own cause"),
        };
        let message =
            format!("Pull leaves the operation's {side} {members} unjudged, because {cause}.");
        notes.push((
            reason,
            message,
            Remedy::implementation("the unjudged members").stated(),
        ));
    }
    notes
}

/// Plain object projections with different property names cannot have the same
/// structural identity. References and composed schemas need the full comparison.
fn plain_properties(schema: JsonRef<'_>) -> Option<JsonRef<'_>> {
    if schema.get("type")?.as_str()? == "object"
        && schema.members()?.all(|field| {
            matches!(
                field.name.as_str().as_deref(),
                Some("type" | "properties" | "required" | "additionalProperties")
            )
        })
    {
        schema.get("properties")
    } else {
        None
    }
}

/// On a reference-free object, adding just a required list can only narrow
/// the matching set. Other edits can change membership in both directions.
fn only_adds_required(held: JsonRef<'_>, proposal: JsonRef<'_>) -> bool {
    let (Some(a), Some(b)) = (plain_properties(held), plain_properties(proposal)) else {
        return false;
    };
    held.get("required").is_none()
        && proposal.get("required").is_some()
        && held.get("additionalProperties").map(JsonRef::text)
            == proposal.get("additionalProperties").map(JsonRef::text)
        && a.to_owned().semantic_eq(&b.to_owned()) == Some(true)
}

fn different_properties(a: Option<JsonRef<'_>>, b: Option<JsonRef<'_>>) -> bool {
    let (Some(a), Some(b)) = (a.and_then(plain_properties), b.and_then(plain_properties)) else {
        return false;
    };
    let (Some(mut left), Some(right)) = (a.members(), b.members()) else {
        return false;
    };
    // One lookup usually distinguishes unrelated objects, even large ones.
    left.len() != right.len()
        || left
            .next()
            .and_then(|m| m.name.as_str())
            .is_some_and(|name| b.get(&name).is_none())
}

struct Pull<'a> {
    interface: &'a ConformantDocument,
    source: &'a str,
    key_prefix: &'a str,
    prepared: &'a analysis::Prepared,
    control: &'a CancellationToken,
    options: &'a crate::Options,
    /// Each target's projection, by its position; `None` for an unsupported target.
    projections: Vec<Option<Result<Projection, projection::Omission>>>,
    relocated: BTreeMap<String, Relocated>,
    source_names: BTreeSet<String>,
    /// The original document, against which its schemas' references resolve.
    original: ComparisonContext,
    /// Every offered input, output and relocated schema, in one document their references
    /// resolve in.
    offered: JsonValue,
    offered_context: ComparisonContext,
    round: Round,
    /// How each existing `schemas` entry compares with the schema relocated under its key,
    /// with the relocated keys the comparison kept as leaves.
    schema_verdicts: RefCell<BTreeMap<String, Judged>>,
    /// Whether only direct references are paired, before any branch is.
    direct_only: bool,
    protected: BTreeSet<String>,
    unassessed_readers: BTreeMap<String, Row>,
    disputed: BTreeSet<renames::Pair>,
    changed_sites: BTreeSet<String>,
    references: OnceCell<openbindings::ReferenceReport>,
    /// What remains of [`RENAME_STEPS`].
    rename_steps: AtomicUsize,
    /// Schema comparisons made.
    #[cfg(test)]
    compared: Cell<usize>,
}

/// What pull finds under one choice of schema names. Another choice starts another round.
#[derive(Default)]
struct Round {
    /// Newly added operations and their source unit indices for rename comparisons.
    operations: BTreeMap<String, (usize, J)>,
    /// Omitted targets with an operation key and a projected contract to compare.
    omitted_operations: BTreeMap<String, usize>,
    names: BTreeMap<String, String>,
    bindings: BTreeMap<String, J>,
    /// The report's entries, each encoded as it is charged.
    added: Vec<String>,
    existing: Vec<String>,
    omitted: Vec<String>,
    missing_files: BTreeSet<String>,
    /// What remains of the report's own budget, `Options.result_bytes`, beside the
    /// additions' bound. Every report entry is charged as it is written, and a schema an
    /// entry copies is checked against what remains before it is copied, so bindings that
    /// each copy one proposal cannot build more than the budget; the whole encoded report
    /// is held to the budget once it is built.
    report: usize,
    /// What remains of the budget, `Options.result_bytes` again, for the schemas pull
    /// copies into the sides it writes through authored member maps ([`through`]).
    sides: Cell<usize>,
    proof_budget: Cell<usize>,
    /// How an existing operation's slot compares with a side pull would write, so bindings
    /// sharing both are compared once.
    judged: Memo<Slots, Judged>,
    /// The same for the part of an operation's input a binding's map takes, by the members it
    /// ignores as well.
    judged_parts: Memo<(Slots, Vec<String>), Judged>,
    /// The directional result for bindings sharing the same old and proposed contract, by
    /// the members left unjudged.
    classified: Memo<(Slots, Vec<String>), Result<Change, Error>>,
    /// The discriminator notices of each target's request body, by its position.
    discriminators: Memo<usize, Result<Vec<Row>, Error>>,
    /// The relocated keys a report entry relies on: each is added, or listed in `existing`
    /// when the document already has an entry under it.
    reached: BTreeSet<String>,
    /// The relocated keys an added operation or a proposed schema refers to.
    needed: BTreeSet<String>,
    /// Reference correspondences observed while judging existing entries. An active pair
    /// is one a proposal or its comparison actually relies on under the document's name.
    correspondences: RefCell<renames::Correspondences>,
    active_renames: RefCell<BTreeSet<renames::Pair>>,
    direct: renames::Correspondences,
    named_proofs: RefCell<BTreeMap<renames::Pair, Verdict>>,
    /// The whole sides we could project through each binding's maps.
    expected: BTreeMap<String, [Option<JsonValue>; 2]>,
    /// The input members each binding with a member map takes, or took before a repair. The
    /// operation can declare others, which are no concern of the binding's.
    taken: BTreeMap<String, BTreeSet<String>>,
    /// Those it declares and the binding's map does not take, for the binding's notice.
    ignored: BTreeMap<String, BTreeSet<String>>,
    edits_slots: bool,
    /// The document and the offers without the annotations a rename can change.
    unannotated: OnceCell<(ComparisonContext, ComparisonContext)>,
}
impl Round {
    fn new(result_bytes: usize) -> Self {
        Self {
            report: result_bytes,
            sides: Cell::new(result_bytes),
            proof_budget: Cell::new(result_bytes),
            ..Self::default()
        }
    }
}
fn offered_document(
    projections: &[Option<Result<Projection, projection::Omission>>],
    relocated: &BTreeMap<String, Relocated>,
) -> Result<JsonValue, Error> {
    // One document holding every offer, so the comparisons select its nodes and their
    // references to `#/schemas/<key>` resolve to the relocated schemas.
    let mut text = String::from(r#"{"openbindings":"0.2.0","operations":{"#);
    let mut first = true;
    for (index, projection) in projections.iter().enumerate() {
        let Some(Ok(projection)) = projection else {
            continue;
        };
        if !first {
            text.push(',');
        }
        first = false;
        text.push_str(&format!(r#""u{index}":{{"input":{}"#, projection.input));
        if let Some(output) = &projection.output {
            text.push_str(&format!(r#","output":{output}"#));
        }
        text.push('}');
    }
    text.push_str(r#"},"schemas":{"#);
    for (index, (key, schema)) in relocated.iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        text.push_str(&format!("{}:{}", crate::stop::quoted(key), schema.schema));
    }
    text.push_str("}}");
    through::parsed(text)
}

type SchemaEntry = (String, String, Row);

impl<'a> Pull<'a> {
    fn new(
        request: &'a PullRequest,
        key_prefix: &'a str,
        prepared: &'a analysis::Prepared,
        control: &'a CancellationToken,
        options: &'a crate::Options,
        projections: Vec<Option<Result<Projection, projection::Omission>>>,
        relocated: BTreeMap<String, Relocated>,
    ) -> Result<Self, Error> {
        let offered = offered_document(&projections, &relocated)?;
        let interface = request.interface();
        Ok(Self {
            interface,
            source: request.source(),
            key_prefix,
            prepared,
            control,
            projections,
            relocated,
            source_names: BTreeSet::new(),
            original: ComparisonContext::new(interface.document().value().clone()),
            offered_context: ComparisonContext::new(offered.clone()),
            offered,
            round: Round::new(options.result_bytes),
            options,
            schema_verdicts: RefCell::default(),
            direct_only: false,
            protected: BTreeSet::new(),
            unassessed_readers: BTreeMap::new(),
            disputed: BTreeSet::new(),
            changed_sites: BTreeSet::new(),
            references: OnceCell::new(),
            rename_steps: AtomicUsize::new(rename_steps()),
            #[cfg(test)]
            compared: Default::default(),
        })
    }

    /// Whether `bytes` more fit the report's budget, checked before they are copied.
    fn room(&self, bytes: usize) -> Result<(), Error> {
        if bytes > self.round.report {
            return Err(Error::over_results("pull-report-limit"));
        }
        Ok(())
    }
    /// Encode one report entry and charge it to the report's budget.
    fn charge<K: Into<String>>(&mut self, entry: BTreeMap<K, J>) -> Result<String, Error> {
        let entry = J::from(entry).text();
        self.room(entry.len())?;
        self.round.report -= entry.len();
        Ok(entry)
    }
    fn exists(&mut self, entry: Row) -> Result<(), Error> {
        let entry = self.charge(entry)?;
        self.round.existing.push(entry);
        Ok(())
    }
    fn omitted(&mut self, entry: Row) -> Result<(), Error> {
        let entry = self.charge(entry)?;
        self.round.omitted.push(entry);
        Ok(())
    }

    /// The offered schema at a pointer of the offered document.
    fn offer_at(&self, pointer: &str) -> Option<SchemaInput> {
        self.offered
            .at(pointer)
            .map(|node| self.offered_context.schema(node.to_owned()))
    }
    fn offered_slot(&self, index: usize, output: bool) -> Option<SchemaInput> {
        let slot = if output { "output" } else { "input" };
        self.offer_at(&format!("/operations/u{index}/{slot}"))
    }
    fn existing_slot(
        &self,
        operation: &openbindings::Operation,
        output: bool,
    ) -> Option<SchemaInput> {
        let schema = if output {
            operation.output()
        } else {
            operation.input()
        };
        schema.map(|s| self.original.schema(s.json()))
    }

    /// How an offered schema compares with an existing one under the comparison profile and
    /// the source puller's reference rule: a reference to a relocated key spelled the same
    /// at the same place on both sides is a leaf, since every such key the comparison
    /// relies on is added or listed in `existing`; every other reference is followed. With
    /// the verdict, the relocated keys kept as leaves, which are the document's `schemas`
    /// entries the comparison relies on: a key reached only through a reference spelled
    /// differently on the two sides was compared where it was followed, and nothing relies
    /// on the document's entry under it.
    fn compare(&self, offered: Option<&SchemaInput>, existing: Option<&SchemaInput>) -> Judged {
        self.compare_accounting(
            offered,
            existing,
            &BTreeSet::new(),
            &ComparisonLimits::default(),
            self.control,
        )
    }

    /// [`Self::compare`] for one pair of slots while looking for renames, where a pair that
    /// takes more work than its size explains is left to [`Self::compare_rename_slots`].
    fn compare_candidate(
        &self,
        offered: Option<&SchemaInput>,
        existing: Option<&SchemaInput>,
    ) -> Judged {
        let bytes = |side: Option<&SchemaInput>| side.map_or(0, |s| s.schema().text().len());
        let bytes = bytes(offered).saturating_add(bytes(existing));
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(bytes.saturating_mul(16).max(MIN_RENAME_WORK));
        let control = self.rename_control();
        self.compare_accounting(offered, existing, &BTreeSet::new(), &limits, &control)
    }

    fn rename_control(&self) -> RenameSteps<'_> {
        RenameSteps {
            control: self.control,
            left: &self.rename_steps,
        }
    }

    fn compare_accounting(
        &self,
        offered: Option<&SchemaInput>,
        existing: Option<&SchemaInput>,
        renamed: &BTreeSet<String>,
        limits: &ComparisonLimits,
        control: &dyn WorkControl,
    ) -> Judged {
        #[cfg(test)]
        self.compared.set(self.compared.get() + 1);
        let relocated = &self.relocated;
        let leaves = RefCell::new(BTreeSet::new());
        let accounted = |reference: ReferenceContext<'_>| {
            if reference.base().is_some() {
                return false;
            }
            if let Some(key) = renames::key(reference.spelling())
                .filter(|key| relocated.contains_key(key.as_ref()))
            {
                leaves.borrow_mut().insert(key.into_owned());
                return true;
            }
            !renamed.is_empty()
                && renames::key(reference.spelling())
                    .is_some_and(|key| renamed.contains(key.as_ref()))
        };
        let verdict = match identical_with_references_and_control(
            offered, existing, &accounted, limits, control,
        ) {
            Ok(true) => Verdict::Same,
            Ok(false) => Verdict::Different,
            Err(_) => Verdict::Unassessed,
        };
        (verdict, leaves.into_inner())
    }

    fn align_refs<'held>(
        &self,
        offered: JsonRef<'_>,
        held: JsonRef<'held>,
    ) -> Result<renames::Alignment<'held>, Error> {
        let alignment = renames::align(offered, held, self, self.control)?;
        let mut observed = self.round.correspondences.borrow_mut();
        for pair in &alignment.pairs {
            observed.insert(pair);
        }
        Ok(alignment)
    }

    /// Compare an offer with a held schema that can spell the same schemas by other names.
    /// References at corresponding positions take the document's names, and are then leaves:
    /// a change inside such a target belongs in the target's own report entry. For a named
    /// schema's own `entry`, a change beside the references that cannot be paired decides.
    fn compare_names(
        &self,
        offered: &JsonValue,
        held: &SchemaInput,
        judged: Judged,
        entry: bool,
    ) -> Result<Compared, Error> {
        let mut compared = Compared::from(judged);
        let alignment = self.align_refs(offered.view(), held.schema().view())?;
        compared.pairs = alignment.retargeted.clone();
        if compared.verdict == Verdict::Same {
            return Ok(compared);
        }
        if let Some(message) = alignment.uncertainty() {
            if !entry || !self.change_outside_uncertain_refs(offered, held, &alignment)? {
                compared.uncertain = Some(message);
                return Ok(compared);
            }
            compared.verdict = Verdict::Different;
        }
        let targets = compared.pairs.iter().map(|(_, to)| to.clone()).collect();
        let Some(value) = alignment.rewritten(&offered.text(), &self.round.sides)? else {
            return Ok(compared);
        };
        let limits = ComparisonLimits::default();
        let (verdict, leaves) = self.compare_rewritten(&value, held, &targets, &limits)?;
        compared.verdict = verdict;
        if verdict == Verdict::Unassessed {
            compared.pairs.clear();
        } else {
            compared.renamed = Some(value);
        }
        if entry || verdict != Verdict::Unassessed {
            compared.leaves = leaves;
        }
        Ok(compared)
    }

    fn compare_rewritten(
        &self,
        value: &JsonValue,
        held: &SchemaInput,
        targets: &BTreeSet<String>,
        limits: &ComparisonLimits,
    ) -> Result<Judged, Error> {
        let input = self.offered_context.schema(value.clone());
        let (verdict, mut leaves) =
            self.compare_accounting(Some(&input), Some(held), targets, limits, self.control);
        // These leaves are accounted for by their pairs, not by the source's key.
        leaves.retain(|key| !targets.contains(key));
        check(self.control)?;
        Ok((verdict, leaves))
    }

    /// `offered` as pull would write it once compared, under the document's own names,
    /// and the relocated keys it refers to beside them.
    fn proposed(
        &self,
        compared: &Compared,
        offered: &JsonValue,
    ) -> Result<(JsonValue, BTreeSet<String>), Error> {
        let Some(value) = &compared.renamed else {
            return Ok((offered.clone(), self.refs([offered.view()])?));
        };
        let mut refs = self.refs([value.view()])?;
        for (_, to) in &compared.pairs {
            refs.remove(to);
        }
        Ok((value.clone(), refs))
    }

    /// The relocated keys `schemas` refer to.
    fn refs<'v>(
        &self,
        schemas: impl IntoIterator<Item = JsonRef<'v>>,
    ) -> Result<BTreeSet<String>, Error> {
        let relocated = |name: &str| self.relocated.contains_key(name);
        let names = renames::references(schemas.into_iter(), &relocated, self.control)?;
        Ok(names.into_iter().map(Cow::into_owned).collect())
    }

    /// How an existing operation's slot compares with `offered`, once per operation, slot
    /// and schema, with the relocated keys the comparison relies on.
    fn judge_slot(
        &self,
        operation: &openbindings::Operation,
        output: bool,
        side: Option<&through::Side>,
    ) -> Judged {
        once(
            &self.round.judged,
            slot_key(operation, output, side),
            || {
                let offered = side.map(|side| self.offered_context.schema(side.value.clone()));
                self.compare(
                    offered.as_ref(),
                    self.existing_slot(operation, output).as_ref(),
                )
            },
        )
    }
    /// How the document's own `schemas` entry under `key` compares with the schema
    /// relocated under it, with the relocated keys the comparison relies on.
    fn schema_verdict(&self, key: &str) -> Judged {
        once(&self.schema_verdicts, key.to_owned(), || {
            let existing = self.interface.schema(key);
            let existing = existing.map(|s| self.original.schema(s.json()));
            let offered = self.offer_at(&format!("/schemas/{key}"));
            self.compare(offered.as_ref(), existing.as_ref())
        })
    }
    /// Whether a schema that changed, among `keys` and those they reach, leaves a constraint
    /// out. It is wider than its source, so as an output it may show a break that is none.
    fn changed_omits(&self, keys: impl IntoIterator<Item = String>) -> bool {
        projection::closure(keys, &self.relocated)
            .iter()
            .any(|key| {
                let schema = self.relocated.get(key);
                schema.is_some_and(|s| s.needs.omitted_constraint)
                    && self.schema_verdict(key).0 != Verdict::Same
            })
    }
    fn has_schema(&self, key: &str) -> bool {
        self.interface.schema(key).is_some()
    }
    /// Every relocated key a projection's slots reach.
    fn reach(&self, index: usize, input: bool, output: bool) -> BTreeSet<String> {
        let Some(Ok(projection)) = &self.projections[index] else {
            return BTreeSet::new();
        };
        let mut keys = Vec::new();
        if input {
            keys.extend(projection.input_refs.iter().cloned());
        }
        if output {
            keys.extend(projection.output_refs.iter().cloned());
        }
        projection::closure(keys, &self.relocated)
    }
    /// The authoring notices of the discriminators target `index`'s request body reaches,
    /// read once a round ([`discriminator::notices`]).
    fn discriminator_notices(&self, index: usize) -> Result<Vec<Row>, Error> {
        once(&self.round.discriminators, index, || {
            let unit = &self.prepared.units[index];
            let work = self.options.limits.schema_fact_work;
            discriminator::notices(self.prepared, unit, work, self.control)
        })
    }

    /// Discover direct correspondence before any unordered branch or missing
    /// operation slot asks for it, independent of binding order.
    /// Reuse the binding's actual authored sides, including renamed wire slots.
    fn collect_direct_pairs(
        &mut self,
        bindings: &[(openbindings::Binding, targets::Bound)],
        binding_projections: &BTreeMap<String, usize>,
        renamed_parts: &BTreeMap<String, JsonValue>,
    ) -> Result<(), Error> {
        if bindings.is_empty() {
            return Ok(());
        }
        let held = self.original.document().view();
        // A held output map can introduce an allOf around the wire projection.
        let has_combinators = ["\"anyOf\"", "\"oneOf\"", "\"allOf\""]
            .iter()
            .any(|keyword| {
                self.offered.text().contains(keyword)
                    || ["operations", "schemas"].into_iter().any(|part| {
                        held.get(part)
                            .is_some_and(|value| value.text().contains(keyword))
                    })
            });
        if !self.relocated.keys().any(|key| !self.has_schema(key))
            || !self
                .original
                .document()
                .view()
                .get("schemas")
                .and_then(JsonRef::members)
                .is_some_and(|mut entries| {
                    entries.any(|entry| {
                        entry
                            .name
                            .as_str()
                            .is_some_and(|name| !renames::Proof::source_has_name(self, &name))
                    })
                })
        {
            return Ok(());
        }

        if !has_combinators
            && !bindings.iter().any(|(binding, target)| {
                let targets::Bound::Target(index, _) = target else {
                    return false;
                };
                let index = *binding_projections.get(binding.key()).unwrap_or(index);
                let Some(Ok(p)) = &self.projections[index] else {
                    return false;
                };
                let op = binding.operation();
                !p.input_refs.is_empty() && op.input().is_none()
                    || !p.output_refs.is_empty() && op.output().is_none()
            })
        {
            return Ok(());
        }
        self.direct_only = true;
        let sides = self.round.sides.get();
        for (binding, target) in bindings {
            let targets::Bound::Target(index, identity) = *target else {
                continue;
            };
            let key = binding.key();
            let projection = *binding_projections.get(key).unwrap_or(&index);
            let renamed = renamed_parts.get(key);
            let Ok(written) = self.written(
                binding,
                index,
                projection,
                identity,
                renamed,
                &mut Vec::new(),
            )?
            else {
                continue;
            };
            let operation = binding.operation();
            let output = written.output.ok().flatten().filter(|_| !written.failure);
            for (output, side) in [(false, written.input.ok().flatten()), (true, output)] {
                let Some(side) = side else { continue };
                if let Some(held) = self.existing_slot(&operation, output) {
                    if !side.unseen() {
                        self.align_refs(side.value.view(), held.schema().view())?;
                    }
                } else if output && !written.maps_output {
                    let reached = self.reach(projection, false, true);
                    self.round.reached.extend(reached);
                }
            }
        }
        self.round.direct = self.schema_correspondences()?;
        self.direct_only = false;
        self.round.sides.set(sides);
        self.round.reached.clear();
        self.round.needed.clear();
        self.round.correspondences.take();
        Ok(())
    }

    fn account_existing(
        &mut self,
        bindings: Vec<(openbindings::Binding, targets::Bound)>,
        binding_projections: &BTreeMap<String, usize>,
        renamed_parts: &BTreeMap<String, JsonValue>,
    ) -> Result<(), Error> {
        let mut candidates = self.rename_candidates(&bindings)?;
        for (binding, target) in bindings {
            check(self.control)?;
            let mut notices = Vec::new();
            let mut cookie_context = None;
            let mut entry = match target {
                targets::Bound::Unrecognized => {
                    if let Some(raw) = binding.data()
                        && let Ok(data) =
                            BindingData::for_kind(raw.view(), self.prepared.graph.kind)
                        && data.additional
                        && let crate::stop::Stop::Refused(why) =
                            self.prepared.additional_method(&data.path, &data.method)
                    {
                        unassessed(why.code(), why.cause(), why.remedy())
                    } else {
                        labelled(
                            "unmatched",
                            "binding-data-unrecognized",
                            "The binding's data is not a target of this kind.",
                            &Remedy::binding_data(""),
                            Row::new(),
                        )
                    }
                }
                targets::Bound::Absent => self.absent(
                    &binding,
                    candidates
                        .as_mut()
                        .map(|found| found.remove(binding.key()).unwrap_or_default()),
                ),
                targets::Bound::Unread(needs) => {
                    let data = binding.data().expect("matched binding has target data");
                    let path = data
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let (message, remedy) = crate::needs::bound_path_item(&path, &needs);
                    self.round
                        .missing_files
                        .extend(needs.resources.iter().cloned());
                    let code = if needs.resources.is_empty() {
                        "operation-description-unavailable"
                    } else {
                        crate::needs::PATH_ITEM_RESOURCE_MISSING
                    };
                    unassessed(code, &message, &remedy)
                }
                targets::Bound::Target(index, identity) => {
                    let unit = &self.prepared.units[index];
                    let described = self.discriminator_notices(index)?;
                    let projection = binding_projections
                        .get(binding.key())
                        .copied()
                        .unwrap_or(index);
                    let (entry, proposed) = self.judge(
                        &binding,
                        index,
                        projection,
                        identity,
                        renamed_parts.get(binding.key()),
                        &mut notices,
                    )?;
                    let index = projection;
                    let needs = match &self.projections[index] {
                        Some(Ok(projection)) => {
                            let mut needs = projection.input_needs.clone();
                            needs.extend(&projection.output_needs);
                            if projection.losses.contains(&projection::BODY_LOSS) {
                                let body_needs = crate::needs::of_body(
                                    &self.prepared.document,
                                    &unit.operation,
                                    self.prepared.kind,
                                    self.control,
                                )?;
                                notices.push(body_loss_notice(
                                    unit,
                                    projection.body_reason.as_ref(),
                                    &body_needs,
                                    "code",
                                ));
                                needs.extend(&body_needs);
                            }
                            needs
                        }
                        _ => crate::needs::of_target(
                            &self.prepared.document,
                            &unit.operation,
                            self.prepared.kind,
                            self.control,
                        )?,
                    };
                    if let Some(uri) = needs.resources.first() {
                        let cause = needs.sentence().unwrap_or_default();
                        let message = Remedy::resource(uri).render(cause);
                        notices.push(notice(
                            "code",
                            "referenced-resource-missing",
                            &message,
                            None,
                            resource_details(&needs),
                        ));
                        self.round.missing_files.extend(needs.resources);
                    } else if needs.omitted_constraint {
                        notices.push(schema_loss_notice("code", &needs));
                    }
                    if let Some(Ok(projection)) = &self.projections[index]
                        && projection.losses.contains(&projection::SEQUENCE_LOSS)
                    {
                        let code = projection::SEQUENCE_LOSS;
                        let message = projection::loss_message(code);
                        notices.push(notice("code", code, message, None, Row::new()));
                    }
                    if unit.deprecated() {
                        notices.push(deprecation_notice(unit, true));
                    }
                    notices.extend(described);
                    if let Some(Ok(projection)) = &self.projections[index] {
                        let held = binding.data();
                        let effective = proposed
                            .as_ref()
                            .map(JsonValue::view)
                            .or_else(|| held.as_ref().map(JsonValue::view));
                        if let Some(data) = held.as_ref()
                            && let Some(note) = wildcard_request_notice("code", unit, data.view())
                        {
                            notices.push(note);
                        }
                        if let Ok(profile) = unit.pull_profile()
                            && let Some(map) = effective.and_then(|data| data.get("input"))
                            && map.kind() == JsonKind::Object
                            && !generated_map(map, projection, profile)
                            && let Some(notice) =
                                self.unmapped_parameters(map, profile, &binding.operation())?
                        {
                            notices.push(notice);
                        }
                        if let Some(ignored) = self.round.ignored.remove(binding.key()) {
                            notices.push(self.ignored_members(&ignored)?);
                        }
                        for parameter in &projection.dropped {
                            notices.push(parameter_notice(
                                "code",
                                unit,
                                parameter,
                                false,
                                self.control,
                            )?);
                        }
                        if let Some(data) = binding.data() {
                            for note in &projection.input_notes {
                                notices.push(input_notice(note, data.view(), "code"));
                            }
                        }
                        for note in &projection.notes {
                            let code = note.0;
                            // A kept selector can read a different type under the same wildcard.
                            let wildcard_json = code == "wildcard-response-json"
                                && held
                                    .as_ref()
                                    .and_then(|data| data.get("responseMedia"))
                                    .is_none_or(|m| {
                                        m.as_str()
                                            .as_deref()
                                            .and_then(crate::media::Media::parse)
                                            .is_some_and(|m| m.is("application", "json"))
                                    });
                            // One that every call of a map without a slot for it meets.
                            let headless = code == "part-header-required"
                                && note.2.as_ref().is_some_and(|remedy| {
                                    held.as_ref().is_some_and(|data| {
                                        data.at("/input/body").is_some()
                                            && data.at(remedy.target()).is_none()
                                    })
                                });
                            if wildcard_json
                                || headless
                                || matches!(
                                    code,
                                    "paths-key-components"
                                        | "content-key-ignored"
                                        | "response-media-excluded"
                                        | "form-item-not-sendable"
                                        | "part-media-required"
                                        | "security-alternative-unavailable"
                                        | "response-key-ignored"
                                        | "text-body-type"
                                        | "content-type-unsatisfiable"
                                )
                            {
                                notices.push(self.projection_notice("code", unit, note));
                            }
                        }
                        cookie_context = projection.cookie_context;
                        if let Some(proposed) = &proposed {
                            let original = held.as_ref().map(JsonValue::view);
                            let selected = proposed.get("responseMedia").and_then(|m| m.as_str());
                            if selected.is_some()
                                && selected
                                    == projection
                                        .data
                                        .get("responseMedia")
                                        .and_then(|m| m.as_str())
                                && selected
                                    != original.and_then(|d| d.get("responseMedia")?.as_str())
                                && let Some(note) = projection
                                    .notes
                                    .iter()
                                    .find(|n| n.0 == "response-media-chosen")
                            {
                                notices.push(self.projection_notice("code", unit, note));
                            }
                            for choice in &projection.part_choices {
                                check(self.control)?;
                                let for_member = |data: Option<JsonRef<'_>>| {
                                    data.and_then(|data| data.get(choice.place()))
                                        .and_then(|parts| parts.get(&choice.name))
                                        .and_then(|value| value.as_str())
                                        .as_deref()
                                        == Some(choice.media.as_str())
                                };
                                if for_member(Some(proposed.view())) && !for_member(original) {
                                    notices.push(notice(
                                        "code",
                                        "part-media-chosen",
                                        &choice.message(),
                                        None,
                                        Row::new(),
                                    ));
                                }
                            }
                        }
                    }
                    entry
                }
            };
            if let Some(data) = binding.data() {
                for (name, mut message) in crate::unexposed_output_headers(data.view()) {
                    check(self.control)?;
                    if name.eq_ignore_ascii_case("Set-Cookie")
                        && let Some(context) = cookie_context.take()
                    {
                        message.push(' ');
                        message.push_str(context);
                    }
                    let remedy = Remedy::binding_data(format!(
                        "/output/header/{}",
                        crate::request::pointer_token(name)
                    ));
                    let details = Row::from([("header", J::str(name))]);
                    notices.push(notice(
                        "code",
                        "output-header-unexposed",
                        &message,
                        &remedy,
                        details,
                    ));
                }
            }
            if let Some(context) = cookie_context {
                notices.push(notice(
                    "code",
                    "response-cookie-not-projected",
                    &format!("{} {context}", projection::COOKIE_NOT_PROJECTED),
                    &cookie_remedy(context),
                    Row::new(),
                ));
            }
            if let Some(reason) = self.unassessed_readers.get(binding.key()) {
                entry = reason.clone();
                self.round.expected.remove(binding.key());
            }
            if !notices.is_empty() {
                entry.insert("notices", rows(notices));
            }
            entry.insert("binding", J::str(binding.key()));
            self.exists(entry)?;
        }
        Ok(())
    }

    /// One notice naming the declared slots an authored map leaves out.
    fn unmapped_parameters(
        &self,
        map: JsonRef<'_>,
        profile: &analysis::Profile,
        operation: &openbindings::Operation,
    ) -> Result<Option<Row>, Error> {
        let mut taken = self.taken_members(operation, map);
        let mut free = Vec::new();
        // A free member name for an optional part whose own name is taken.
        let mut other = |part: &str, location: &str, name: &str| {
            let own = taken.contains(name);
            let member = own.then(|| projection::qualified(location, name, &mut taken))?;
            free.push(format!("{} for {part}", crate::stop::quoted(&member)));
            Some(J::Str(member))
        };
        let mut parameters = Vec::new();
        let mut names = Vec::new();
        let mut bytes = 0usize;
        for (location, declared) in &profile.parameters {
            check(self.control)?;
            let given = map.get(location);
            if *location == FORM_DATA && given.is_some_and(rest_form) {
                continue;
            }
            let slots: BTreeSet<_> = given
                .and_then(|v| v.members())
                .into_iter()
                .flatten()
                .filter_map(|slot| slot.name.as_str())
                .map(|name| {
                    if *location == "header" {
                        Cow::Owned(name.to_ascii_lowercase())
                    } else {
                        name
                    }
                })
                .collect();
            for (name, required) in declared
                .iter()
                .filter(|(name, _)| !slots.contains(name.as_str()))
            {
                check(self.control)?;
                let name = profile.declared_name(location, name);
                let label = format!("{location} {}", crate::stop::quoted(name));
                let mut parameter = Row::from([("in", J::str(location)), ("name", J::str(name))]);
                let member = (!required).then(|| other(&label, location, name)).flatten();
                parameter.extend(member.map(|member| ("member", member)));
                let parameter = J::from(parameter);
                bytes = bytes.saturating_add(label.len() + parameter.text().len() + 2);
                self.room(bytes)?;
                names.push(label);
                parameters.push(parameter);
            }
        }
        let mut details = Row::from([("parameters", J::Arr(parameters))]);
        if profile.body.is_some()
            && !profile.body_required
            && map.get("body").is_none()
            && let Some(member) = other("the request body", "body", PAYLOAD_MEMBER)
        {
            details.insert("body", Row::from([("member", member)]).into());
        }
        let mut message = match names.as_slice() {
            [] if free.is_empty() => return Ok(None),
            [] => "The member map leaves out the declared request body.".into(),
            [name] => format!("The member map leaves out the declared {name} parameter."),
            _ => format!(
                "The member map leaves out the declared parameters {}.",
                names.join(", ")
            ),
        };
        if !free.is_empty() {
            let free = free.join(", ");
            message +=
                &format!(" An input member has the name pull would use. Free names are {free}.");
        }
        Ok(Some(notice(
            "code",
            "parameters-not-mapped",
            &message,
            &Remedy::binding_data("/input"),
            details,
        )))
    }

    /// The input members the map of `binding` takes: those it names now, which a repair can
    /// drop, and those of `side`, what pull would write for it. `None` without a map, or when
    /// a rest slot takes every member.
    fn taken_by(
        &self,
        binding: &openbindings::Binding,
        side: &through::Side,
    ) -> Option<BTreeSet<String>> {
        let data = binding.data()?;
        let map = data.get("input").filter(|m| m.kind() == JsonKind::Object)?;
        let named = crate::binding::mapped_members(map);
        let given = side.value.get("properties").and_then(|p| p.members());
        (!named.rest).then(|| {
            (given.into_iter().flatten())
                .filter_map(|member| member.name.as_str())
                .chain(named.names)
                .map(Cow::into_owned)
                .collect()
        })
    }

    /// How the input `operation` declares, itself or through plain references to the
    /// document's schemas, is judged for a map taking only the members `taken`. What it copies
    /// is charged to `budget`.
    fn part_taken(
        &self,
        operation: &openbindings::Operation,
        taken: &BTreeSet<String>,
        budget: &Cell<usize>,
    ) -> Result<Declared, Error> {
        let Some(input) = operation.input().map(|input| input.json()) else {
            return Ok(Declared::Whole);
        };
        let schemas = self.original.document().get("schemas");
        let mut held = input.view();
        for _ in 0..32 {
            let plain = held.members().into_iter().flatten().all(|m| {
                (m.name.as_str()).is_some_and(|name| name == "$ref" || through::annotation(&name))
            });
            let Some(reference) = held.get("$ref").filter(|_| plain) else {
                break;
            };
            let target = reference.as_str().and_then(|reference| {
                let key = renames::key(&reference)?;
                schemas?.get(key.as_ref())
            });
            let Some(target) = target else {
                return Ok(Declared::Whole);
            };
            held = target;
        }
        if through::unsplit(held) {
            return Ok(Declared::Unsplit);
        }
        let Some((text, ignored)) = through::only(held, taken) else {
            return Ok(Declared::Whole);
        };
        through::charge(budget, text.len())?;
        Ok(Declared::Part(Part {
            judged: self.original.schema(through::parsed(text)?),
            held: held.to_owned(),
            ignored,
        }))
    }

    /// The notice of declared input members the binding's map does not take, which changes
    /// nothing and asks for nothing.
    fn ignored_members(&self, ignored: &BTreeSet<String>) -> Result<Row, Error> {
        self.room(ignored.iter().map(|name| name.len() + 3).sum())?;
        let names: Vec<_> = ignored.iter().cloned().collect();
        let message = match names.as_slice() {
            [name] => format!(
                "The binding's member map does not take the input member {}. A call ignores its value (OA31-044).",
                crate::stop::quoted(name)
            ),
            _ => format!(
                "The binding's member map does not take the input members {}. A call ignores their values (OA31-044).",
                listed(&names)
            ),
        };
        let members = names.into_iter().map(J::Str).collect();
        let details = Row::from([("members", J::Arr(members))]);
        Ok(notice(
            "code",
            "input-members-not-taken",
            &message,
            None,
            details,
        ))
    }

    /// Whether the operation declares an input member that pull's own map gives an optional
    /// slot and the binding's map does not take: the author left it out, so the map is not one
    /// pull would complete. An input whose members cannot be told apart may declare any.
    fn leaves_out(
        &self,
        operation: &openbindings::Operation,
        data: &BindingData<'_>,
        projection: &Projection,
        profile: &analysis::Profile,
    ) -> Result<bool, Error> {
        let (Some(map), Some(written)) = (data.input, projection.data.get("input")) else {
            return Ok(false);
        };
        let taken = crate::binding::mapped_members(map);
        if taken.rest {
            return Ok(false);
        }
        let names: BTreeSet<_> = taken.names.into_iter().map(Cow::into_owned).collect();
        let scratch = Cell::new(self.options.result_bytes);
        let declared = self.part_taken(operation, &names, &scratch)?;
        let left = |member: JsonRef<'_>| {
            member.as_str().is_some_and(|name| match &declared {
                Declared::Whole => false,
                Declared::Part(part) => part.ignored.contains(&*name),
                Declared::Unsplit => !names.contains(&*name),
            })
        };
        Ok(LOCATIONS.into_iter().any(|location| {
            let slots = written.get(location).and_then(|slots| slots.members());
            slots.into_iter().flatten().any(|slot| {
                left(slot.value)
                    && (slot.name.as_str()).is_some_and(|name| !requires(profile, location, &name))
            })
        }) || !profile.body_required && written.get("body").is_some_and(left))
    }

    /// The input member names an added slot of `map` cannot take: those `map` names, and
    /// those the operation's input holds.
    fn taken_members(
        &self,
        operation: &openbindings::Operation,
        map: JsonRef<'_>,
    ) -> BTreeSet<String> {
        let input = operation.input().map(|input| input.json());
        let input = input.as_ref().map(JsonValue::view);
        let named = input.and_then(|input| {
            let reference = input.get("$ref")?.as_str()?;
            let key = renames::key(&reference)?;
            self.original
                .document()
                .view()
                .get("schemas")?
                .get(key.as_ref())
        });
        let held = named.or(input).and_then(|schema| schema.get("properties"));
        let held = held.and_then(|held| held.members()).into_iter().flatten();
        crate::binding::mapped_members(map)
            .names
            .into_iter()
            .chain(held.filter_map(|member| member.name.as_str()))
            .map(Cow::into_owned)
            .collect()
    }

    /// Prefer matches in both directions. A new target can fit several old maps,
    /// and an old binding can fit several additions with the same input and output. `None`
    /// when [`RENAME_STEPS`] ran out first: what was found by then may be one of several.
    fn rename_candidates(
        &self,
        bindings: &[(openbindings::Binding, targets::Bound)],
    ) -> Result<Option<BTreeMap<String, Vec<String>>>, Error> {
        let mut pairs = Vec::new();
        let mut old_best = BTreeMap::new();
        let mut new_best = BTreeMap::new();
        for (binding, target) in bindings {
            if !matches!(target, targets::Bound::Absent) {
                continue;
            }
            let Some(raw) = binding.data() else { continue };
            let Ok(Some(data)) = BindingData::mapped(raw.view()) else {
                continue;
            };
            let operation = binding.operation();
            let held = operation.input().map(|s| s.json());
            let additions = self
                .round
                .operations
                .iter()
                .map(|(key, (index, _))| (key, *index, false));
            let omissions = self
                .round
                .omitted_operations
                .iter()
                .map(|(key, index)| (key, *index, true));
            for (key, index, omitted) in additions.chain(omissions) {
                check(self.control)?;
                if self.rename_steps.load(Relaxed) == 0 {
                    return Ok(None);
                }
                let offered = self
                    .offered
                    .at(&format!("/operations/u{index}"))
                    .expect("added operation");
                let properties = offered
                    .get("input")
                    .and_then(|s| s.get("properties"))
                    .and_then(|p| p.members());
                if offered.get("output").is_none() && properties.is_none_or(|p| p.len() == 0) {
                    continue;
                }
                let direct =
                    !different_properties(offered.get("input"), held.as_ref().map(JsonValue::view))
                        && ((!omitted && self.reuse(&operation, index, true).0 == Verdict::Same)
                            || self.renamed_slots(&operation, index)?);
                if direct
                    || self
                        .mapped_candidate(binding, index, Some(omitted))?
                        .is_some()
                {
                    let (path, method) = self.prepared.units[index].target();
                    let rank = (
                        method == data.method,
                        path.split('/')
                            .map(|s| s.contains('{'))
                            .eq(data.path.split('/').map(|s| s.contains('{'))),
                        path.split('/')
                            .zip(data.path.split('/'))
                            .filter(|(a, b)| a == b)
                            .count(),
                    );
                    let old = binding.key();
                    let best = old_best.entry(old).or_insert(rank);
                    *best = (*best).max(rank);
                    let best = new_best.entry(key).or_insert(rank);
                    *best = (*best).max(rank);
                    self.room(
                        std::mem::size_of_val(pairs.as_slice())
                            .saturating_add(std::mem::size_of_val(&(old, key, rank))),
                    )?;
                    pairs.push((old, key, rank, omitted));
                }
            }
        }
        if self.rename_steps.load(Relaxed) == 0 {
            return Ok(None);
        }
        let mut result = BTreeMap::<String, Vec<String>>::new();
        let mut bytes = 0usize;
        for (old, key, rank, omitted) in pairs {
            if rank == old_best[old] && rank == new_best[key] {
                bytes = bytes.saturating_add(key.len() + self.source.len() + "bindings/.".len());
                self.room(bytes)?;
                result.entry(old.to_owned()).or_default().push(if omitted {
                    format!("operations/{key}")
                } else {
                    format!("bindings/{key}.{}", self.source)
                });
            }
        }
        Ok(Some(result))
    }

    fn renamed_slots(
        &self,
        operation: &openbindings::Operation,
        index: usize,
    ) -> Result<bool, Error> {
        let same = |output| {
            let offered = self.offered_slot(index, output);
            let held = self.existing_slot(operation, output);
            self.compare_rename_slots(offered.as_ref(), true, held.as_ref())
        };
        Ok(same(false)? && same(true)?)
    }

    /// `projected` says the offer resolves in the offered document, not the original. The
    /// caller knows which context it built the offer in. Exports of two documents are separate
    /// buffers whatever they hold, so neither their addresses nor their bytes can tell.
    fn compare_rename_slots(
        &self,
        offered: Option<&SchemaInput>,
        projected: bool,
        existing: Option<&SchemaInput>,
    ) -> Result<bool, Error> {
        let (Some(offer), Some(held)) = (offered, existing) else {
            return Ok(offered.is_none() == existing.is_none());
        };
        let contexts = &self.round.unannotated;
        let (original, projected_context) = match contexts.get() {
            Some(pair) => pair,
            None => {
                let original =
                    renames::annotation_context(self.original.document().view(), self.control)?;
                let offered = renames::annotation_context(self.offered.view(), self.control)?;
                contexts.get_or_init(|| (original, offered))
            }
        };
        let offer_context = if projected {
            projected_context
        } else {
            original
        };
        let offer = offer_context.schema(renames::without_openapi_annotations(
            offer.schema().view(),
            self.control,
        )?);
        let held = original.schema(renames::without_openapi_annotations(
            held.schema().view(),
            self.control,
        )?);
        // Candidate evidence must compare the actual targets, including a named
        // schema that may be the reason pull omitted an operation.
        let control = self.rename_control();
        // Most pairs differ at once, and the first comparison stops there. It writes out every
        // path to a shared schema, though, so past a little work the other one decides, which
        // reads each schema once but reads all of both.
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(MIN_RENAME_WORK);
        let (offer, held) = (Some(&offer), Some(&held));
        let quick =
            identical_with_references_and_control(offer, held, &|_| false, &limits, &control);
        let same = quick.or_else(|_| {
            identical_with_control(offer, held, &ComparisonLimits::default(), &control)
        });
        check(self.control)?;
        Ok(same.unwrap_or(false))
    }

    /// `candidates` is `None` when pull stopped looking for renames ([`Self::rename_candidates`]).
    fn absent(&self, binding: &openbindings::Binding, candidates: Option<Vec<String>>) -> Row {
        let data = binding.data();
        let text = |name| data.as_ref()?.get(name)?.as_str();
        let path = text("path").unwrap_or_default();
        let method = text("method").unwrap_or_default();
        let (mut message, remedy) = if let Some(token) = text("additionalMethod")
            && let crate::stop::Stop::Refused(why) = self.prepared.additional_method(&path, &token)
        {
            (why.cause().to_owned(), why.remedy().clone())
        } else if let Some((message, remedy)) = self.prepared.missing_method(&path, &method) {
            (message.into(), remedy)
        } else {
            (
                format!(
                    "The source has no operation at path {} and method {method}.",
                    crate::stop::quoted(&path)
                ),
                Remedy::binding_data("/path"),
            )
        };
        if candidates.is_none() {
            message.push_str(RENAMES_UNSOUGHT);
        }
        let candidates = candidates.unwrap_or_default();
        if candidates.len() > 1 {
            message.push_str(" Possible renames are ");
            message.push_str(
                &candidates
                    .iter()
                    .map(|key| crate::stop::quoted(key))
                    .collect::<Vec<_>>()
                    .join(" or "),
            );
            message.push('.');
        }
        let mut details = Row::new();
        if !candidates.is_empty() {
            let keys = candidates.iter().map(|c| J::str(c)).collect();
            details.insert("renameCandidates", J::Arr(keys));
        }
        labelled("unmatched", "target-absent", &message, &remedy, details)
    }

    /// The old binding can realize this addition through its authored maps.
    /// Keep the remapped data for an alias that elects the same operation. Looking for a
    /// `rename`, which says whether pull omits the target, allows other annotations.
    fn mapped_candidate(
        &self,
        binding: &openbindings::Binding,
        index: usize,
        rename: Option<bool>,
    ) -> Result<Option<JsonValue>, Error> {
        // Trial projections are discarded. A single comparison is bounded like a
        // projected side, but its copies never consume the report's side budget.
        let scratch = Cell::new(self.options.result_bytes);
        match self.try_mapped_candidate(binding, index, &scratch, rename) {
            Err(e) if e.code() == "pull-result-limit" => Ok(None),
            result => result,
        }
    }

    fn try_mapped_candidate(
        &self,
        binding: &openbindings::Binding,
        index: usize,
        scratch: &Cell<usize>,
        rename: Option<bool>,
    ) -> Result<Option<JsonValue>, Error> {
        let unit = &self.prepared.units[index];
        let (Ok(profile), Some(Ok(projection)), Some(raw)) = (
            unit.pull_profile(),
            &self.projections[index],
            binding.data(),
        ) else {
            return Ok(None);
        };
        let Ok(Some(original)) = BindingData::mapped(raw.view()) else {
            return Ok(None);
        };
        let operation = binding.operation();
        // A map that only renames the body preserves its schema. Reject an
        // unrelated object before retargeting the map and copying that schema.
        if let Some(map) = original.input
            && map.members().is_some_and(|m| m.len() == 1)
            && let Some(Slot::Member(member)) = map.get("body").and_then(|v| Slot::read(v, true))
            && let Some(held) = operation.input().map(|s| s.json())
            && let Some(properties) = plain_properties(held.view())
            && different_properties(
                self.offered
                    .at(&format!("/operations/u{index}/input"))
                    .and_then(|input| projection.payload_schema(input)),
                properties.get(&member),
            )
        {
            return Ok(None);
        }
        let (path, method) = unit.target();
        let Some(fixed) =
            targets::rename_slots(&raw, &original, path, method, unit.additional(), false)?
        else {
            return Ok(None);
        };
        let mut data = BindingData::read(fixed.view()).expect("retargeted binding");
        if data.unusable(profile).is_some()
            || !data.failure.is_empty()
            || data.response_records
            || projects_authored_body(&mut data, profile, Some(projection))
            || data.part_media.is_some()
            || original.part_media.is_some()
            || data.query_part_media.is_some()
            || original.query_part_media.is_some()
            || data
                .response_media
                .as_ref()
                .is_some_and(|m| profile.responses.broadens_key(m))
            || crate::invocation::constant_defects(
                &data,
                self.prepared,
                profile,
                self.options,
                self.control,
            )
            .is_err()
        {
            return Ok(None);
        }
        let leaves_out = self.leaves_out(&operation, &data, projection, profile)?;
        for output in [false, true] {
            let mapped = if output {
                data.output
                    .as_ref()
                    .map(|map| through::output(map, projection, &self.offered, index, scratch))
            } else {
                data.input
                    .filter(|map| leaves_out || !generated_map(*map, projection, profile))
                    .map(|map| {
                        through::input(
                            map,
                            projection,
                            profile,
                            &self.offered,
                            index,
                            None,
                            scratch,
                        )
                    })
            }
            .transpose()?;
            let offered = match mapped {
                Some(Ok(side)) if !side.whole && side.unjudged.is_empty() => Some(side.value),
                Some(_) => return Ok(None),
                None => self.offered_slot(index, output).map(|s| s.schema().clone()),
            };
            let mut held = self.existing_slot(&operation, output);
            if !output && let Some(map) = data.input {
                let named = [original.input, Some(map)].into_iter().flatten();
                let named: Vec<_> = named.map(crate::binding::mapped_members).collect();
                if !named.iter().any(|members| members.rest) {
                    let names = named.into_iter().flat_map(|members| members.names);
                    let taken = names.map(Cow::into_owned).collect();
                    if let Declared::Part(part) = self.part_taken(&operation, &taken, scratch)? {
                        held = Some(part.judged);
                    }
                }
            }
            // A renamed offer spells the document's names and resolves in the original.
            let mut projected = false;
            let side = if let Some(schema) = offered {
                Some(
                    match renames::named(schema.view(), &self.round.names, scratch, self.control)? {
                        Some(named) => self.original.schema(named),
                        None => {
                            projected = true;
                            self.offered_context.schema(schema)
                        }
                    },
                )
            } else {
                None
            };
            let (side, held) = (side.as_ref(), held.as_ref());
            let same = match rename {
                None => self.compare(side, held).0 == Verdict::Same,
                Some(omitted) => {
                    !omitted && self.compare_candidate(side, held).0 == Verdict::Same
                        || self.compare_rename_slots(side, projected, held)?
                }
            };
            if !same {
                return Ok(None);
            }
        }
        Ok(Some(fixed))
    }

    /// What pull would write for one held binding of target `target` through projection
    /// `index`, or the entry that says why it writes nothing.
    fn written(
        &self,
        binding: &openbindings::Binding,
        target: usize,
        index: usize,
        identity: targets::Identity,
        renamed: Option<&JsonValue>,
        notices: &mut Vec<Row>,
    ) -> Result<Result<Written, Row>, Error> {
        let unit = &self.prepared.units[target];
        let held = binding.data().expect("matched binding has target data");
        let original = renamed.unwrap_or(&held);
        let refused = |stop| match stop {
            crate::stop::Stop::Refused(refusal) => {
                let remedy = refusal.remedy().clone().stated();
                Ok(Err(unassessed(
                    refusal.code(),
                    &refusal.sentence(),
                    &remedy,
                )))
            }
            crate::stop::Stop::Ended(_) => Err(Error::cancelled()),
        };
        let data = match BindingData::read(original.view()) {
            Err(unacted) => return refused(crate::invocation::unacted_refusal(unacted)),
            Ok(data) => data,
        };
        if let Err(stop) = crate::expression::check(&data.expressions, self.control) {
            return refused(stop);
        }
        if data.expressions.each().next().is_some()
            && let Err(unacted) = BindingData::for_kind(original.view(), self.prepared.graph.kind)
        {
            return refused(crate::invocation::unacted_refusal(unacted));
        }
        let profile = match unit.pull_profile() {
            Ok(profile) => profile,
            Err(reason) => {
                if let Some(needs) = self.prepared.unread_path_item(unit.target().0) {
                    let (message, remedy) = crate::needs::bound_path_item(&data.path, &needs);
                    let code = crate::needs::PATH_ITEM_RESOURCE_MISSING;
                    return Ok(Err(unassessed(code, &message, &remedy)));
                }
                let (message, remedy, _) = self.explained(unit, reason.code, None, false)?;
                return Ok(Err(unassessed(reason.code, &message, &remedy)));
            }
        };
        // A missing or withdrawn election is not authority to choose a replacement.
        let post_or_put = matches!(data.method.as_ref(), "post" | "put");
        if (profile
            .body
            .as_ref()
            .is_some_and(|body| body.by_format() || body.wildcard_unelected())
            || post_or_put && data.media.is_some()
            || profile.kind == crate::Kind::Swagger20
                && (profile.body.is_some() || data.method == "patch"))
            && let Some((code, said, remedy)) = data.request_media_problem(profile)
        {
            return Ok(Err(unassessed(code, &said, &remedy)));
        }
        // An election the target no longer declares, or declares twice alike, is the author's
        // to change, required body or optional, in every kind. Removing it, or writing pull's
        // choice in its place, would switch the request format unannounced.
        if let Some(media) = data.media.as_deref()
            && let Some(body) = profile.body.as_ref()
            && (!body.matches(media) || body.ties(media))
        {
            return Ok(Err(unassessed(
                "media-unmatched",
                &body.unchosen(Some(media)),
                &Remedy::binding_data("/media"),
            )));
        }
        if let (Some(form), Some(media)) = (&profile.form, data.media.as_deref())
            && let Err((code, _, said, remedy)) = form.elect(Some(media), false)
        {
            return Ok(Err(unassessed(code, &said, &remedy)));
        }
        // An optional body pull no longer projects is still the author's to place, never
        // a slot for a repair to remove or a call to send under a guessed algorithm.
        if data.media.is_none()
            && !profile.body_required
            && let Some(body) = profile.body.as_ref().filter(|body| body.needs_election())
            && (data.expressions.input.is_some()
                || data.input.is_some_and(|map| map.get("body").is_some()))
        {
            let remedy = Remedy::binding_data("/media").stated();
            return Ok(Err(unassessed(
                "request-media-unchosen",
                &body.unchosen(None),
                &remedy,
            )));
        }
        if let Some(row) = expression_unjudged(binding, &data.expressions) {
            // A call refuses what no input can repair, so no expression is worth keeping there.
            if let Some((code, _, said, remedy)) = data.unusable_because(profile) {
                return Ok(Err(unassessed(code, &said, &remedy)));
            }
            return Ok(Err(row));
        }
        let body_slot = data
            .input
            .and_then(|map| Slot::read(map.get("body")?, true));
        if let Some((message, remedy)) = data.rest_body_mismatch(profile) {
            return Ok(Err(unassessed("member-map-unusable", &message, &remedy)));
        }
        let form_choice = (profile.body_required || data.input.is_none() || body_slot.is_some())
            .then(|| {
                profile.body.as_ref()?.non_object_form_choice(
                    data.media.as_deref(),
                    profile.body_required,
                    || match &body_slot {
                        Some(Slot::Member(name)) => {
                            Remedy::input(format!("/{}", crate::request::pointer_token(name)))
                        }
                        Some(Slot::Rest) => Remedy::input(""),
                        Some(Slot::Const(_)) => Remedy::binding_data("/input/body/const"),
                        None => Remedy::input("/body"),
                    },
                )
            })
            .flatten();
        if let Some(message) = data.unmatched_response(profile) {
            notices.push(notice(
                "code",
                "response-media-unmatched",
                &message,
                &Remedy::binding_data("/responseMedia"),
                Row::new(),
            ));
        }
        if let Some(choice) = profile
            .body
            .as_ref()
            .and_then(|body| body.excluded_choice(data.media.as_deref()))
        {
            // Another choice or implementation is a step. A description that declares no
            // other media type is not wrong.
            let remedy = Some(&choice.remedy).filter(|remedy| remedy.kind() != "description");
            notices.push(notice(
                "code",
                MEDIA_EXCLUDED,
                &choice.cause,
                remedy,
                Row::new(),
            ));
        }
        let projection = match &self.projections[index] {
            Some(Ok(projection)) => projection,
            Some(Err(reason))
                if matches!(
                    reason.code,
                    FORM_NON_OBJECT
                        | FORM_NON_ARRAY
                        | CHARSET_UNSENDABLE
                        | "request-media-unchosen"
                ) && let Some((code, message, remedy)) = form_choice =>
            {
                return Ok(Err(unassessed(code, &message, &remedy)));
            }
            Some(Err(reason))
                if reason.code == projection::FORM_UNIMPLEMENTED
                    && profile.whole_query.is_some()
                    && let Some(message) = &reason.message =>
            {
                return Ok(Err(unassessed(reason.code, message, &reason.remedy)));
            }
            Some(Err(reason))
                if matches!(
                    reason.code,
                    FORM_CONTENT_TYPE | FORM_PART | projection::FORM_UNIMPLEMENTED
                ) && let Some(parts) = data.part_media
                    && let Some(body) = &profile.body =>
            {
                let described = if let Some((sent, mut form)) = body.elect(data.media.as_deref()) {
                    let multipart = crate::media::Media::parse(sent)
                        .is_some_and(|m| m.is("multipart", "form-data"));
                    form.part_media = Some(parts);
                    part_entries(Some(parts))
                        .find_map(|(name, choice)| {
                            crate::form::check_part_media(form, multipart, &name, &choice)
                                .err()
                                .map(|why| {
                                    (
                                        why,
                                        Remedy::binding_data(format!(
                                            "/partMedia/{}",
                                            crate::request::pointer_token(&name)
                                        )),
                                    )
                                })
                        })
                        .or_else(|| {
                            body.form_defect(data.media.as_deref(), Some(parts))
                                .map(|d| (d.sentence, d.remedy))
                        })
                        .or_else(|| {
                            body.form_unprojected(data.media.as_deref(), Some(parts))
                                .map(|(message, _)| (message, reason.remedy.clone()))
                        })
                } else {
                    None
                };
                let (message, remedy) = match described {
                    Some(described) => described,
                    None => {
                        let (message, remedy, _) =
                            self.explained(unit, reason.code, None, false)?;
                        (message, remedy)
                    }
                };
                return Ok(Err(unassessed(reason.code, &message, &remedy)));
            }
            Some(Err(reason)) => {
                if let Some(message) = &reason.message {
                    return Ok(Err(unassessed(reason.code, message, &reason.remedy)));
                }
                let given = Some(&reason.remedy);
                let (message, remedy, _) = self.explained(unit, reason.code, given, false)?;
                return Ok(Err(unassessed(reason.code, &message, &remedy)));
            }
            None => unreachable!("every available profile has a projection attempt"),
        };
        if body_slot.is_some()
            && data
                .input
                .is_some_and(|m| generated_map(m, projection, profile))
            && projection.losses.contains(&projection::BODY_LOSS)
            && form_choice.is_none()
        {
            let (reason, limited) = match &projection.body_reason {
                Some((reason, step)) => (reason.as_str(), step.is_some()),
                None => ("Pull cannot represent the saved request body.", false),
            };
            let remedy = if limited {
                Remedy::implementation("the declared request body")
            } else {
                unit.body_content()
            };
            return Ok(Err(unassessed(projection::BODY_LOSS, reason, &remedy)));
        }
        let mut proposal = Proposal {
            data: renamed.cloned(),
            form_choice,
            ..Proposal::default()
        };
        if !matches!(body_slot, Some(Slot::Member(_)))
            && let Some((code, message, remedy)) = &proposal.form_choice
        {
            let why = (*code, message.to_string(), remedy.clone());
            proposal.unassessed(why);
        }
        let chosen = projection.data.get("media").and_then(|m| m.as_str());
        let keeps_media = |data: &BindingData<'_>| {
            // A form's `media` that names no form type is refused above.
            profile.form.is_some() && data.media.is_some()
                || data
                    .media
                    .as_deref()
                    .zip(profile.body.as_ref())
                    .is_some_and(|(media, body)| body.applies_chosen(media, chosen.as_deref()))
        };
        let remove_selector = projection.shared_response
            && data
                .response_media
                .as_ref()
                .is_some_and(|m| profile.responses.matches_success_content(m));
        let keeps_response = |data: &BindingData<'_>| {
            !remove_selector
                && data
                    .response_media
                    .as_ref()
                    .is_some_and(|m| profile.responses.supports(m))
        };
        let retargeted = match identity {
            targets::Identity::Exact => None,
            targets::Identity::OperationId if data.input.is_none() => {
                let keep_media = keeps_media(&data)
                    || data
                        .media
                        .as_deref()
                        .zip(profile.body.as_ref())
                        .is_some_and(|(media, body)| {
                            part_entries(data.part_media).any(|(name, choice)| {
                                body.matches_part_media(Some(media), &name, &choice)
                            })
                        });
                Some(with_authored(
                    original.view(),
                    projection.data.view(),
                    keep_media,
                    keeps_response(&data),
                    profile.whole_query_given_as_text(),
                    &part_media_for_pull(
                        &data,
                        projection,
                        profile,
                        if keep_media {
                            data.media.as_deref()
                        } else {
                            chosen.as_deref()
                        },
                    ),
                    &query_part_media_for_pull(&data, projection, profile),
                )?)
            }
            targets::Identity::Template | targets::Identity::OperationId => {
                let (path, method) = unit.target();
                let Some(fixed) = targets::rename_slots(
                    original,
                    &data,
                    path,
                    method,
                    unit.additional(),
                    matches!(identity, targets::Identity::Template),
                )?
                else {
                    return Ok(Err(unassessed(
                        "binding-repair-unavailable",
                        "No member map can keep the input at every renamed path slot.",
                        &Remedy::binding_data("/input/path"),
                    )));
                };
                Some(fixed)
            }
        };
        let (raw, data) = if let Some(fixed) = &retargeted {
            self.room(fixed.text().len())?;
            proposal.data = Some(fixed.clone());
            (
                fixed,
                BindingData::read(fixed.view()).expect("retarget preserves valid binding data"),
            )
        } else {
            (original, data)
        };
        let operation = binding.operation();
        // Preserve the binding's spelling of the representation used for this projection.
        let authored_media = keeps_media(&data);
        let other_key = !authored_media
            && data
                .media
                .as_deref()
                .zip(profile.body.as_ref())
                .is_some_and(|(media, body)| body.matches(media));
        let own_response = keeps_response(&data);
        let media = if authored_media || other_key {
            data.media.as_deref()
        } else {
            chosen.as_deref()
        };
        let parts = part_media_for_pull(&data, projection, profile, media);
        let body_unjudged = if proposal.form_choice.is_some() {
            let required = match (&body_slot, operation.input()) {
                (Some(Slot::Member(member)), Some(input)) => input
                    .json()
                    .get("required")
                    .and_then(|r| r.elements())
                    .is_some_and(|mut names| {
                        names.any(|name| name.as_str().as_deref() == Some(member.as_ref()))
                    }),
                _ => false,
            };
            Some(Why::NonObjectForm { required })
        } else if other_key {
            Some(Why::Media)
        } else if changes_part_projection(projection, profile, media, &parts) {
            Some(Why::PartMedia)
        } else {
            None
        };
        // The input side is pull's when its member map is one pull writes, and the author
        // left none of the members it would take to the operation alone.
        let leaves_out = self.leaves_out(&operation, &data, projection, profile)?;
        let generated = data
            .input
            .filter(|map| !leaves_out && generated_map(*map, projection, profile))
            .or_else(|| {
                if !projection.authored_body || data.input.is_some() {
                    return None;
                }
                let range_parts = data.part_media.is_some()
                    && profile.body.as_ref().is_some_and(|body| {
                        body.selection(data.media.as_deref())
                            .is_some_and(|selected| body.range_only_selection(selected))
                    });
                (operation.input().is_none() || range_parts)
                    .then(|| projection.data.get("input"))
                    .flatten()
            })
            .filter(|_| body_unjudged.is_none());
        let input = if let Some(map) = generated {
            // An exact pull would regenerate this map. Check that the positional
            // repair survives that judgment before proposing it.
            if retargeted.is_some()
                && let Some(written) = projection.data.get("input")
                && map.to_owned().semantic_eq(&written.to_owned()) != Some(true)
                && (original
                    .get("input")
                    .is_some_and(|old| !generated_map(old, projection, profile))
                    || targets::replaces_path_member(map, written))
            {
                return Ok(Err(unassessed(
                    "binding-repair-unavailable",
                    "The next pull would take the repaired member map for its own and change its input members.",
                    &Remedy::binding_data("/input/path"),
                )));
            }
            let fixed = with_authored(
                raw.view(),
                projection.data.view(),
                authored_media,
                own_response,
                profile.whole_query_given_as_text(),
                &parts,
                &query_part_media_for_pull(&data, projection, profile),
            )?;
            if raw.semantic_eq(&fixed) != Some(true) {
                proposal.data = Some(fixed);
            }
            Ok(self.own_side(projection, index, false))
        } else {
            // The author's map, repaired where the wire now requires it, is judged through
            // itself: the input it gives the target now is the input pull would write.
            let map = data.input;
            let taken = map.map(|map| self.taken_members(&operation, map));
            let mut taken = taken.unwrap_or_default();
            // An input whose members cannot be told apart may hold any name, so no optional
            // slot is added beside it.
            let scratch = Cell::new(self.options.result_bytes);
            if let (Some(_), Some(own)) = (map, projection.data.get("input"))
                && let Declared::Unsplit = self.part_taken(&operation, &taken, &scratch)?
            {
                let own = crate::binding::mapped_members(own);
                taken.extend(own.names.into_iter().map(Cow::into_owned));
            }
            let repair = |moves: &MovedSlots<'_>| {
                let raw = raw.view();
                wire(raw, &data, profile, projection, own_response, moves, &taken)
                    .map(|fixed| fixed.text())
            };
            let moves = map
                .filter(|_| !matches!(identity, targets::Identity::Template))
                .map(|map| moved_slots(map, profile))
                .unwrap_or_default();
            let repaired = self.repair_wire(profile, &moves, repair)?;
            match repaired
                .map(|fixed| checked_repair(&fixed, profile))
                .transpose()
            {
                Err((message, remedy)) => {
                    Err(("binding-repair-unavailable", message.to_string(), remedy))
                }
                Ok(repaired) => {
                    let map = match &repaired {
                        Some(fixed) => fixed.get("input").filter(|m| m.kind() == JsonKind::Object),
                        None => data.input,
                    };
                    // A repair can remove the last authored slot, or introduce
                    // a required slot under its generated name. Do not propose
                    // a subset that the next pull would silently expand. It expands none
                    // whose missing member the operation declares.
                    if repaired.is_some()
                        && !leaves_out
                        && let Some(map) = map
                        && generated_map(map, projection, profile)
                        && projection.data.get("input").is_none_or(|written| {
                            map.to_owned().semantic_eq(&written.to_owned()) != Some(true)
                        })
                    {
                        return Ok(Err(unassessed(
                            "binding-repair-unavailable",
                            "The next pull would take the repaired member map for its own and change its input members.",
                            &Remedy::binding_data("/input"),
                        )));
                    }
                    let side = match map {
                        Some(map) => through::input(
                            map,
                            projection,
                            profile,
                            &self.offered,
                            index,
                            body_unjudged,
                            &self.round.sides,
                        )?
                        .map(Some)
                        .map_err(|message| {
                            let remedy = Remedy::binding_data("/input");
                            ("input-map-not-assessed", message.into(), remedy)
                        }),
                        // A repair of a binding passing its input as the native request
                        // leaves it so; the repair is the proposal.
                        None if repaired.is_some() => Ok(None),
                        None => Err((
                            "input-not-mapped",
                            "Pull leaves the operation's input unjudged, because the binding has no member map.".into(),
                            Remedy::binding_data("/input"),
                        )),
                    };
                    proposal.data = repaired.or(proposal.data);
                    side
                }
            }
        };
        // The output side is pull's when the binding adapts no response. An output member
        // map is judged through itself, as an input map is.
        let output = if own_response
            && data.response_media.as_ref().is_some_and(|m| {
                projection
                    .data
                    .get("responseMedia")
                    .and_then(|v| v.as_str())
                    .is_some_and(|choice| choice != m.canonical())
            }) {
            Err((
                "output-adapted",
                "Pull leaves the operation's output unjudged, because the binding selects another responseMedia than pull projects.".into(),
                Remedy::binding_data("/responseMedia"),
            ))
        } else if data.response_records {
            Err((
                "output-adapted",
                "Pull leaves the operation's output unjudged, because the binding's responseRecords gives one value for each record or event, and the description does not say whether its response schema describes one or the whole content. Compare the output with one record or event yourself.".into(),
                Remedy::binding_data("/responseRecords").stated(),
            ))
        } else if let Some(map) = &data.output {
            through::output(map, projection, &self.offered, index, &self.round.sides)?
                .map(Some)
                .map_err(|message| {
                    (
                        "output-adapted",
                        message.into(),
                        Remedy::binding_data("/output"),
                    )
                })
        } else {
            Ok(self.own_side(projection, index, true))
        };
        Ok(Ok(Written {
            input,
            output,
            maps_output: data.output.is_some(),
            failure: raw.get("failure").is_some(),
            remove_selector,
            proposal,
        }))
    }

    /// The side of target `index` as `projection` gives it, with no map between.
    fn own_side(
        &self,
        projection: &Projection,
        index: usize,
        output: bool,
    ) -> Option<through::Side> {
        let unread = projection.unread_members.iter().filter(|_| !output);
        Some(through::Side {
            value: self.offered_slot(index, output)?.schema().clone(),
            generated: Some(index),
            unjudged: unread.map(|member| (member.clone(), Why::Unread)).collect(),
            whole: output && projection.output_unread,
        })
    }

    /// Judge one held binding of target `target`, side by side: each side pull would write
    /// is compared with the operation once. With the entry, the binding data it proposes.
    fn judge(
        &mut self,
        binding: &openbindings::Binding,
        target: usize,
        index: usize,
        identity: targets::Identity,
        renamed: Option<&JsonValue>,
        notices: &mut Vec<Row>,
    ) -> Result<(Row, Option<JsonValue>), Error> {
        let Written {
            input,
            output,
            maps_output,
            failure,
            remove_selector,
            mut proposal,
        } = match self.written(binding, target, index, identity, renamed, notices)? {
            Ok(written) => written,
            Err(row) => return Ok((row, None)),
        };
        let Some(Ok(projection)) = &self.projections[index] else {
            unreachable!("a written side has a projection");
        };
        let operation = binding.operation();
        match input {
            Ok(Some(side)) => {
                let declared = match self.taken_by(binding, &side) {
                    Some(taken) => {
                        let declared = self.part_taken(&operation, &taken, &self.round.sides)?;
                        self.round.taken.insert(binding.key().to_owned(), taken);
                        declared
                    }
                    None => Declared::Whole,
                };
                if let Declared::Part(part) = &declared
                    && !part.ignored.is_empty()
                {
                    let ignored = part.ignored.clone();
                    self.round.ignored.insert(binding.key().to_owned(), ignored);
                }
                self.judge_side(
                    &operation,
                    false,
                    &side,
                    &declared,
                    &mut proposal,
                    projection,
                )?
            }
            Ok(None) => {}
            Err(why) => proposal.unassessed(why),
        }
        let mut external = None;
        match output {
            Err(why) => proposal.unassessed(why),
            // `failure` maps other responses to values pull does not project, so beside it
            // only an output equal to what the 2xx gives is judged.
            Ok(side) if failure => {
                let (verdict, leaves) = self.judge_slot(&operation, true, side.as_ref());
                if verdict != Verdict::Same {
                    let at = crate::request::pointer_token(binding.key());
                    let remedy = Remedy::obi_document(format!("/bindings/{at}")).stated();
                    proposal.unassessed(("output-adapted", FAILURE.into(), remedy));
                }
                if maps_output {
                    proposal.reached.extend(leaves);
                }
            }
            Ok(None) => {
                if operation.output().is_some() {
                    proposal.remove_output = true;
                    proposal.change(Change::Breaking);
                }
            }
            Ok(Some(side)) if !maps_output && operation.output().is_none() => {
                let mut refs = projection.output_refs.clone();
                let value = self.name_missing_side(side.value, &mut refs)?;
                proposal.sides[1] = Some(value);
                proposal.change(Change::Dangerous);
                proposal
                    .reached
                    .extend(projection::closure(refs, &self.relocated));
            }
            Ok(Some(side)) => {
                if !maps_output
                    && proposal.change.is_none()
                    && proposal.data.is_none()
                    && proposal.unjudged.is_empty()
                    && let Some(uri) = &projection.external_output_reference
                    && let Some(schema) = operation.output().map(|output| output.json())
                    && schema.view().members().is_some_and(|m| m.len() == 1)
                    && schema.get("$ref").and_then(|r| r.as_str()).as_deref() == Some(uri.as_str())
                {
                    external = Some(uri);
                } else if projection.records {
                    self.judge_records(&operation, &side, &mut proposal, projection, notices)?;
                } else {
                    let whole = &Declared::Whole;
                    self.judge_side(&operation, true, &side, whole, &mut proposal, projection)?;
                }
            }
        }
        let external = external.map(|uri| {
            let resource = uri.split('#').next().unwrap_or(uri);
            let uri = crate::stop::quoted(&crate::needs::display_uri(uri));
            judged_parts_current(
                &format!(
                    "The whole output refers to {uri}, and pull cannot see changes inside that file."
                ),
                &Remedy::resource(resource),
            )
        });
        self.round.reached.append(&mut proposal.reached);
        if let Some(row) = external {
            return Ok((row, None));
        }
        if proposal.unjudged.is_empty() {
            let expected = std::mem::take(&mut proposal.expected);
            self.round
                .expected
                .insert(binding.key().to_owned(), expected);
        }
        // Changed data changes every request, whatever the sides' change.
        if proposal.data.is_some() {
            proposal.change(Change::Dangerous);
        }
        let Some(change) = proposal.change else {
            // A binding passes the row 64 check only if every unassessed side was
            // successfully compared around the members pull cannot judge.
            let decisive = proposal
                .unjudged
                .iter()
                .find(|(reason, _, _)| *reason != ONLY_UNJUDGED_MEMBERS)
                .or_else(|| proposal.unjudged.first());
            let row = match decisive {
                Some((ONLY_UNJUDGED_MEMBERS, _, remedy)) => judged_parts_current(
                    &proposal.said("Pull found no difference outside the unjudged members."),
                    remedy,
                ),
                Some((reason, message, remedy)) => {
                    unassessed(reason, &proposal.said(message), remedy)
                }
                None => Row::from([("status", J::str("current"))]),
            };
            return Ok((row, None));
        };
        self.round.edits_slots |=
            proposal.sides.iter().any(Option::is_some) || proposal.remove_output;
        let held = binding.data().expect("matched binding has target data");
        let message = proposal.said(&stale_said(
            held.view(),
            &operation,
            &proposal,
            identity,
            remove_selector,
            self.control,
        ));
        let mut fields = Row::new();
        let [input, output] = &proposal.sides;
        for (name, value) in [
            ("data", &proposal.data),
            ("input", input),
            ("output", output),
        ] {
            if let Some(value) = value {
                self.room(value.text().len())?;
                fields.insert(name, J::Raw(value.text().into_owned()));
            }
        }
        if proposal.remove_output {
            fields.insert("remove", J::Arr(vec![J::str("output")]));
        }
        let row = Row::from([
            ("status", J::str("stale")),
            ("change", J::str(change.label())),
            ("proposal", J::from(fields)),
            ("message", J::str(&message)),
        ]);
        Ok((row, proposal.data))
    }

    /// Try the location move with the same input-independent constant checks a call uses.
    /// Fall back to the ordinary repair if the binding cannot be sent.
    fn repair_wire(
        &self,
        profile: &analysis::Profile,
        moves: &MovedSlots<'_>,
        repair: impl Fn(&MovedSlots<'_>) -> Option<String>,
    ) -> Result<Option<String>, Error> {
        let moved = if moves.is_empty() {
            None
        } else {
            repair(moves).filter(|fixed| {
                let Ok(value) = JsonValue::parse_with_limits(fixed, crate::admitted_json_limits())
                else {
                    return false;
                };
                BindingData::read(value.view()).is_ok_and(|data| {
                    data.unusable(profile).is_none()
                        && crate::invocation::constant_defects(
                            &data,
                            self.prepared,
                            profile,
                            self.options,
                            self.control,
                        )
                        .is_ok()
                })
            })
        };
        check(self.control)?;
        Ok(moved.or_else(|| repair(&MovedSlots::new())))
    }

    /// An absent slot cannot establish a name. Follow only a unique pair
    /// observed on this source's other slots, and only for an unchanged,
    /// fully read leaf. Equal shapes alone cannot establish identity.
    fn name_missing_side(
        &self,
        value: JsonValue,
        refs: &mut BTreeSet<String>,
    ) -> Result<JsonValue, Error> {
        let mut names = BTreeMap::new();
        for from in refs.iter() {
            check(self.control)?;
            if !self.has_schema(from)
                && let Some(to) = self.round.direct.target(from)
                && let Some(schema) = self.relocated.get(from)
                && !schema.unread
                && schema.refs.is_empty()
                && let Some(held) = self.interface.schema(&to)
                && let Some(offered) = self.offer_at(&format!("/schemas/{from}"))
                && offered.schema().semantic_eq(&held.json()) == Some(true)
            {
                names.insert(from.clone(), crate::stop::quoted(&renames::fragment(&to)));
            }
        }
        if let Some(named) = renames::named(value.view(), &names, &self.round.sides, self.control)?
        {
            refs.retain(|key| !names.contains_key(key));
            return Ok(named);
        }
        Ok(value)
    }

    /// Judge one side pull writes for a binding, `side`, against the operation's input or
    /// `output`, as the source-puller contract judges an entry: equal is current, different
    /// is stale with what pull would write now. A side with members it leaves unjudged is
    /// compared again with each of them `{}` on both sides, so a difference there decides
    /// nothing: when only such members differ, the side stays unassessed, naming them; when
    /// a judged part differs, pull proposes the side with the operation's own schema at each
    /// of them, and the stale entry names them.
    fn judge_side(
        &self,
        operation: &openbindings::Operation,
        output: bool,
        side: &through::Side,
        declared: &Declared,
        proposal: &mut Proposal,
        projection: &Projection,
    ) -> Result<(), Error> {
        let part = match declared {
            Declared::Part(part) => Some(part),
            Declared::Whole | Declared::Unsplit => None,
        };
        let needs = [&projection.input_needs, &projection.output_needs][usize::from(output)];
        let partial = !side.unjudged.is_empty();
        let (held, judged) = match part {
            Some(part) => {
                let ignored = part.ignored.iter().cloned().collect();
                let key = (slot_key(operation, output, Some(side)), ignored);
                let judged = once(&self.round.judged_parts, key, || {
                    let offered = self.offered_context.schema(side.value.clone());
                    self.compare(Some(&offered), Some(&part.judged))
                });
                (Some(part.judged.clone()), judged)
            }
            None => (
                self.existing_slot(operation, output),
                self.judge_slot(operation, output, Some(side)),
            ),
        };
        let mut relied = judged.1.clone();
        let mut compared = match &held {
            Some(held) if !side.whole && !partial => {
                self.compare_names(&side.value, held, judged, false)?
            }
            Some(held) if !side.unseen() => {
                // The name at a matched reference position is visible even when
                // some constraints of the referenced schema were unavailable.
                // Use it for additions without proposing a change to that schema.
                self.align_refs(side.value.view(), held.schema().view())?;
                judged.into()
            }
            _ => judged.into(),
        };
        let slot = operation_slot(operation.key(), output);
        compared.change_behind(self.changed_sites.contains(&slot));
        if !side.whole && !partial {
            proposal.expected[usize::from(output)] = Some(side.value.clone());
        }
        let mut notes = Vec::new();
        let mut parts = held.clone().map(|held| (side.value.clone(), held));
        let decided = match compared.verdict {
            Verdict::Same => !side.unseen(),
            Verdict::Different => !side.whole && !partial,
            Verdict::Unassessed => side.whole || !partial,
        };
        if !decided && partial {
            notes = unjudged_notes(&side.unjudged, output, proposal.form_choice.as_ref());
            parts = match &held {
                Some(held) => self.judged_parts(side, held)?,
                None => None,
            };
            let bound = |why: &Why| matches!(why, Why::NonObjectForm { .. });
            compared = match &parts {
                Some((offered, held)) => {
                    let offer = self.offered_context.schema(offered.clone());
                    let judged = self.compare(Some(&offer), Some(held));
                    self.compare_names(offered, held, judged, false)?
                }
                None if held.is_none() && !side.unjudged.values().any(bound) => {
                    (Verdict::Different, BTreeSet::new()).into()
                }
                None => (Verdict::Unassessed, BTreeSet::new()).into(),
            };
        }
        let names = &self.round.active_renames;
        names.borrow_mut().extend(compared.pairs.iter().cloned());
        if let Some(message) = compared.uncertain {
            let remedy = Remedy::obi_document("/schemas").stated();
            proposal.unassessed((renames::AMBIGUOUS, message, remedy));
            proposal.reached.extend(compared.leaves);
            return Ok(());
        }
        let missing = || {
            let cause = needs.sentence()?;
            Some((
                "referenced-resource-missing",
                cause.into(),
                needs.resource_remedy()?,
            ))
        };
        const LOSSY: &str = "schema-contract-not-projected";
        if compared.verdict != Verdict::Different
            && let Some(note) = notes.iter_mut().find(|(reason, ..)| *reason == LOSSY)
            && let Some(missing) = missing()
        {
            *note = missing;
        }
        if compared.verdict == Verdict::Same {
            for (_, message, remedy) in notes {
                proposal.unassessed((ONLY_UNJUDGED_MEMBERS, message, remedy));
            }
            proposal.reached.extend(compared.leaves);
            return Ok(());
        }
        if compared.verdict == Verdict::Unassessed || side.whole {
            let comparison = Remedy::implementation("comparison of the held and offered schemas");
            proposal.unassessed(if !notes.is_empty() {
                let cause = "Pull could not compare the schemas around the unjudged members.";
                (
                    "comparison-around-members-unavailable",
                    cause.into(),
                    comparison,
                )
            } else if compared.verdict == Verdict::Unassessed {
                ("comparison-unavailable", COMPARISON.into(), comparison)
            } else {
                missing().unwrap_or_else(|| {
                    let message = if output {
                        OUTPUT_NOT_PROJECTED
                    } else {
                        INPUT_NOT_PROJECTED
                    };
                    let remedy = Remedy::implementation("the declared schema constraints");
                    (LOSSY, message.into(), remedy)
                })
            });
            for note in notes {
                proposal.unassessed(note);
            }
            relied.append(&mut compared.leaves);
            proposal.reached.append(&mut relied);
            return Ok(());
        }
        if matches!(declared, Declared::Unsplit) {
            let place = operation_slot(operation.key(), false);
            let remedy = Remedy::obi_document(place).stated();
            proposal.unassessed(("input-map-not-assessed", UNSPLIT_INPUT.into(), remedy));
            for note in notes {
                proposal.unassessed(note);
            }
            proposal.reached.append(&mut relied);
            return Ok(());
        }
        for note in notes {
            proposal.unassessed(note);
        }
        // The old operation is the target contract, the projection its candidate
        // realization. The SDK chooses the inclusion direction for the slot. The proposal
        // preserves the members left unjudged, so only the judged parts are compared.
        let omits = output
            && (projection.output_omits
                || self.changed_omits(projection.output_refs.iter().cloned()));
        proposal.change(match &parts {
            Some((offered, held)) => {
                let ignored = part.into_iter().flat_map(|part| &part.ignored);
                let members = side.unjudged.keys().chain(ignored).cloned().collect();
                let key = (slot_key(operation, output, Some(side)), members);
                once(&self.round.classified, key, || {
                    // A part is judged as a closed object. An operation whose input admits
                    // undeclared members loses values where a proposal declares one.
                    let whole = |schema: &JsonValue| match part {
                        Some(part) => {
                            let none = BTreeSet::new();
                            let text = through::beside(schema.view(), part.held.view(), &none);
                            through::charge(&self.round.sides, text.len())?;
                            through::parsed(text)
                        }
                        None => Ok(schema.clone()),
                    };
                    let offered = self.offered_context.schema(whole(offered)?);
                    let held = self.original.schema(whole(held.schema())?);
                    self.schema_change(output, &held, &offered, omits)
                })?
            }
            None => Change::Dangerous,
        });
        let offered = parts.as_ref().map_or(&side.value, |(offered, _)| offered);
        let (mut value, mut refs) = self.proposed(&compared, offered)?;
        if held.is_none() && !partial {
            value = self.name_missing_side(value, &mut refs)?;
        }
        if partial && let Some(held) = &held {
            // What it relies on: the judged parts, and each member left unjudged that it
            // keeps as projected, which the operation does not declare.
            let own = |member: &str| held.schema().get("properties")?.get(member);
            let projected = |member: &str| side.value.get("properties")?.get(member);
            let members = side.unjudged.keys().map(String::as_str).collect();
            let text = through::rewrite(value.view(), &members, |member| {
                own(member)
                    .or_else(|| projected(member))
                    .map(|schema| schema.text().into_owned())
            })
            .ok_or_else(through::over_limit)?;
            through::charge(&self.round.sides, text.len())?;
            let kept = members.iter().filter(|member| own(member).is_none());
            refs.extend(self.refs(kept.filter_map(|member| projected(member)))?);
            value = through::parsed(text)?;
        }
        if let Some(part) = part {
            let text = through::beside(value.view(), part.held.view(), &part.ignored);
            through::charge(&self.round.sides, text.len())?;
            value = through::parsed(text)?;
        }
        // A proposed side relies on every schema it reaches.
        let refs = projection::closure(refs, &self.relocated);
        proposal.sides[usize::from(output)] = Some(value);
        proposal.reached.extend(refs);
        Ok(())
    }

    /// `side` and the held schema with each member the side leaves unjudged set to `{}`.
    /// `None` unless both are objects whose members can be told apart ([`through::rewrite`]).
    fn judged_parts(
        &self,
        side: &through::Side,
        held: &SchemaInput,
    ) -> Result<Option<(JsonValue, SchemaInput)>, Error> {
        // A proposal must preserve the held body's contract. Without its own property
        // schema it may have constraints that cannot be copied into the projected input.
        let declares = |member: &str| held.schema().get("properties")?.get(member);
        if side.unjudged.iter().any(|(member, why)| {
            matches!(why, Why::NonObjectForm { .. }) && declares(member).is_none()
        }) {
            return Ok(None);
        }
        let members = side.unjudged.keys().map(String::as_str).collect();
        let blank = |schema| through::rewrite(schema, &members, |_| Some("{}".into()));
        let (Some(offered), Some(held)) = (blank(side.value.view()), blank(held.schema().view()))
        else {
            return Ok(None);
        };
        through::charge(&self.round.sides, offered.len() + held.len())?;
        let held = self.original.schema(through::parsed(held)?);
        Ok(Some((through::parsed(offered)?, held)))
    }

    /// Judge the output of a binding that reads a sequence record by record. The side is
    /// judged as any other, except that pull withdraws a proposed output that admits values
    /// the held one rejects: what it projects of a record may be wider than what arrives, so
    /// the change is not shown to be safe, and an authored output is never widened. An output
    /// written for the whole sequence, an array, is one that a record's schema would widen.
    fn judge_records(
        &self,
        operation: &openbindings::Operation,
        side: &through::Side,
        proposal: &mut Proposal,
        projection: &Projection,
        notices: &mut Vec<Row>,
    ) -> Result<(), Error> {
        let (change, reached) = (proposal.change, proposal.reached.clone());
        self.judge_side(
            operation,
            true,
            side,
            &Declared::Whole,
            proposal,
            projection,
        )?;
        if proposal.sides[1].is_none() || operation.output().is_none() {
            return Ok(());
        }
        // The key judge_side classified the side under, read back from its memo.
        let members: Vec<String> = side.unjudged.keys().cloned().collect();
        let key = (slot_key(operation, true, Some(side)), members);
        let widened = matches!(
            self.round.classified.borrow().get(&key),
            Some(Ok(Change::Breaking))
        );
        if !widened {
            return Ok(());
        }
        proposal.sides[1] = None;
        proposal.expected[1] = None;
        proposal.change = change;
        proposal.reached = reached;
        let message = format!(
            "The binding reads a sequential response record by record, each record its own output value, and the output pull would write admits values the operation's output rejects, so writing it would widen the authored output. {RECORDS_KEPT}"
        );
        let at = crate::request::pointer_token(operation.key());
        let remedy = Remedy::obi_document(format!("/operations/{at}/output")).stated();
        notices.push(notice(
            "code",
            RECORDS_INDETERMINATE,
            &message,
            &remedy,
            Row::new(),
        ));
        proposal.unassessed((RECORDS_INDETERMINATE, message, remedy));
        Ok(())
    }

    /// What the change does to callers. `omits` says that `offered`, an output, leaves out a
    /// keyword that its source has.
    fn schema_change(
        &self,
        output: bool,
        held: &SchemaInput,
        offered: &SchemaInput,
        omits: bool,
    ) -> Result<Change, Error> {
        // A `pattern` limits strings, so one left out can explain only these findings.
        const VALUES: [&str; 5] = ["anyOf", "const", "enum", "maxLength", "minLength"];
        #[cfg(test)]
        self.compared.set(self.compared.get() + 1);
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(1_000_000_000);
        let direction = if output {
            Direction::Output
        } else {
            Direction::Input
        };
        let result = compare_with_control(direction, held, offered, &limits, self.control);
        check(self.control)?;
        let broken = result.is_ok_and(|answer| {
            let doubtful = omits && answer.finding().is_some_and(|f| VALUES.contains(&f));
            answer.verdict() == Compatibility::Incompatible && !doubtful
        });
        Ok(if broken {
            Change::Breaking
        } else {
            Change::Dangerous
        })
    }

    fn projection_notice(
        &self,
        field: &'static str,
        unit: &analysis::Unit,
        (code, message, remedy): &(&str, String, Option<Remedy>),
    ) -> Row {
        let remedy = match *code {
            projection::DEFAULT_ONLY
            | projection::DEFAULT_RESPONSE
            | "wildcard-response-json"
            | "paths-key-components"
            | "content-key-ignored"
            | "response-media-excluded"
            | "form-item-not-sendable"
            | "path-template-shared"
            | "parameter-bound-as-constant"
            | "part-header-left-out"
            | "part-transfer-encoding" => None,
            code => Some(remedy.clone().unwrap_or_else(|| match code {
                "response-media-chosen" => Remedy::binding_data("/responseMedia").stated(),
                "relative-server-url" if self.options.caller_base_url => {
                    Remedy::context("/server/baseUrl")
                }
                "relative-server-url" => Remedy::description("/servers"),
                "response-key-ignored" => {
                    Remedy::description(format!("{}/responses", unit.source_ref))
                }
                // The schema admits no string, so no value satisfies it and the media type.
                "text-body-type" => unit.body_content(),
                _ => unreachable!("projection notes have a designated remedy"),
            })),
        };
        notice(field, code, message, &remedy, Row::new())
    }

    /// Offer one target no existing binding of the source binds.
    fn offer(
        &mut self,
        index: usize,
        unmatched: &[(openbindings::Binding, targets::Bound)],
    ) -> Result<(), Error> {
        let unit = &self.prepared.units[index];
        let key = match unit.key.as_deref() {
            Some(key) if !self.key_prefix.is_empty() => {
                self.room(self.key_prefix.len().saturating_add(key.len()))?;
                Some(Cow::Owned(format!("{}{key}", self.key_prefix)))
            }
            key => key.map(Cow::Borrowed),
        };
        let key = key.as_deref();
        let projection = match (unit.pull_profile(), &self.projections[index]) {
            (Ok(_), Some(Err(reason))) if let Some(message) = reason.message.clone() => {
                return self.omit(key, reason.code, &message, unit, reason.remedy.clone());
            }
            (Ok(_), Some(Err(reason))) => {
                return self.omit_profile(key, unit, reason.code, Some(reason.remedy.clone()));
            }
            (Err(failure), _) => {
                return self.omit_profile(key, unit, failure.code, None);
            }
            (Ok(_), Some(Ok(projection))) => projection,
            (Ok(_), None) => unreachable!("every available profile has a projection attempt"),
        };
        let Some(key) = key else {
            return self.omit(
                None,
                "operation-key-unresolved",
                KEY_UNRESOLVED,
                unit,
                Remedy::description(format!("{}/operationId", unit.source_ref)),
            );
        };
        let binding_key = format!("{key}.{}", self.source);
        // The key is never changed to avoid a binding that holds it; the report names that
        // binding and its source, which may be this one's own unmatched binding.
        if let Some(holder) = self.interface.binding(&binding_key) {
            let message = format!(
                "The generated binding key {binding_key} is already held by a binding of source {}.",
                holder.source_key()
            );
            return self.omit_with_details(
                Some(key),
                "binding-key-occupied",
                &message,
                unit,
                Remedy::obi_document(format!(
                    "/bindings/{}",
                    crate::request::pointer_token(&binding_key)
                )),
                BTreeMap::from([("binding", J::str(&format!("bindings/{binding_key}")))]),
            );
        }
        let mut data = projection.data.clone();
        let mut reached = self.reach(index, true, true);
        reached.retain(|key| !self.round.names.contains_key(key));
        let (realized, reused) = match self.interface.operation_identified_by(key) {
            None => {
                // An addition never claims the author's shape: every schema it needs that
                // the document holds must be the one relocated under that key.
                for schema in reached
                    .iter()
                    .filter(|k| self.has_schema(k))
                    .cloned()
                    .collect::<Vec<_>>()
                {
                    match self.schema_verdict(&schema).0 {
                        Verdict::Same => {}
                        Verdict::Different => {
                            return self.schema_conflict(key, &schema);
                        }
                        Verdict::Unassessed => {
                            return self.omit(
                                Some(key),
                                "comparison-unavailable",
                                COMPARISON,
                                unit,
                                Remedy::implementation(
                                    "comparison of the held and offered schemas",
                                ),
                            );
                        }
                    }
                }
                let operation = self.operation(index)?;
                self.round
                    .operations
                    .insert(key.to_owned(), (index, operation));
                let sides = [false, true].map(|output| self.offered_slot(index, output));
                let mut refs = self.refs(sides.iter().flatten().map(|s| s.schema().view()))?;
                refs.retain(|key| !self.round.names.contains_key(key));
                self.round.needed.extend(refs);
                (key.to_owned(), false)
            }
            Some(existing) => {
                let mut matched = None;
                if existing.key() != key {
                    for (old, _) in unmatched.iter().filter(|(b, target)| {
                        matches!(target, targets::Bound::Absent)
                            && b.operation_key() == existing.key()
                    }) {
                        if let Some(fixed) = self.mapped_candidate(old, index, None)? {
                            if matched.is_some() {
                                matched = None;
                                break;
                            }
                            matched = Some(fixed);
                        }
                    }
                }
                if let Some(fixed) = matched {
                    data = fixed;
                    self.round.reached.extend(reached.iter().cloned());
                } else {
                    match self.reuse(&existing, index, false) {
                        (Verdict::Same, leaves) => self.round.reached.extend(leaves),
                        (Verdict::Different, _) => {
                            return self.conflict(key, &existing, index);
                        }
                        (Verdict::Unassessed, _) => {
                            return self.omit(
                                Some(key),
                                "comparison-unavailable",
                                COMPARISON,
                                unit,
                                Remedy::implementation(
                                    "comparison of the held and offered schemas",
                                ),
                            );
                        }
                    }
                }
                (existing.key().to_owned(), true)
            }
        };
        if !reused {
            self.round.reached.extend(reached);
        }
        let binding = Row::from([
            ("operation", J::str(&realized)),
            ("source", J::str(self.source)),
            ("data", J::Raw(data.text().into_owned())),
        ]);
        self.round
            .bindings
            .insert(binding_key.clone(), binding.into());
        let mut entry = Row::from([
            ("binding", J::str(&binding_key)),
            ("operation", J::str(&realized)),
        ]);
        let mut notices = self.discriminator_notices(index)?;
        if unit.deprecated() {
            notices.insert(0, deprecation_notice(unit, false));
        }
        if !notices.is_empty() {
            entry.insert("notices", rows(notices));
        }
        if reused {
            entry.insert("reused", J::Bool(true));
        }
        let mut missing = Vec::new();
        let lossy = self.lossy(unit, projection, key, data.view(), &mut missing)?;
        if !lossy.is_empty() {
            entry.insert("lossy", rows(lossy));
        }
        self.round.missing_files.extend(missing);
        let entry = self.charge(entry)?;
        self.round.added.push(entry);
        Ok(())
    }
    /// What an added binding does not carry of its target, or what pull chose for it, in
    /// report order, and the resources `missing` from the source.
    fn lossy(
        &self,
        unit: &analysis::Unit,
        projection: &Projection,
        key: &str,
        data: JsonRef<'_>,
        missing: &mut Vec<String>,
    ) -> Result<Vec<Row>, Error> {
        const FIELD: &str = "reasonCode";
        let mut entries = Vec::new();
        // An `operationId` the key is not, and why.
        if let Some(note) = &unit.key_note {
            let note = if self.key_prefix.is_empty() {
                Cow::Borrowed(note.as_str())
            } else {
                Cow::Owned(format!(
                    "{note} The pull's prefixed operation key is {}.",
                    crate::stop::quoted(key)
                ))
            };
            entries.push(notice(
                FIELD,
                "operation-id-not-used",
                &note,
                None,
                Row::new(),
            ));
        }
        for note in &projection.input_notes {
            entries.push(input_notice(note, data, FIELD));
        }
        if let Some(note) = wildcard_request_notice(FIELD, unit, data) {
            entries.push(note);
        }
        if let Some((message, remedy)) = &projection.request_media_note {
            entries.push(notice(
                FIELD,
                "request-media-chosen",
                message,
                remedy,
                Row::new(),
            ));
        }
        for note in &projection.notes {
            entries.push(self.projection_notice(FIELD, unit, note));
        }
        for choice in &projection.part_choices {
            let message = choice.message();
            entries.push(notice(
                FIELD,
                "part-media-chosen",
                &message,
                None,
                Row::new(),
            ));
        }
        for name in &projection.legacy_binary {
            let message = format!(
                "The form member {} is sent as text/plain, though its schema describes binary data (OA31-078, OA31-079).",
                crate::stop::quoted(name),
            );
            let details = Row::from([("name", J::str(name))]);
            entries.push(notice(
                FIELD,
                "form-legacy-binary-format",
                &message,
                None,
                details,
            ));
        }
        for code in &projection.losses {
            match *code {
                // Each parameter left out, or kept as a member in place of a constant, is
                // disclosed by itself, naming the parameter and its location.
                projection::PARAMETER_LOSS => {
                    for parameter in &projection.dropped {
                        entries.push(parameter_notice(
                            FIELD,
                            unit,
                            parameter,
                            false,
                            self.control,
                        )?);
                    }
                }
                projection::CONSTANT_LOSS => {
                    for parameter in &projection.unsent_constants {
                        entries.push(parameter_notice(
                            FIELD,
                            unit,
                            parameter,
                            true,
                            self.control,
                        )?);
                    }
                }
                projection::OCTETS_LOSS => {
                    for name in &projection.octets {
                        let message = octets_message(name, projection.urlencoded);
                        let details = Row::from([("name", J::str(name))]);
                        entries.push(notice(FIELD, code, &message, None, details));
                    }
                }
                // A schema left out, or an optional body none can be sent under, names
                // what the references it depends on need.
                projection::BODY_LOSS => {
                    let needs = crate::needs::of_body(
                        &self.prepared.document,
                        &unit.operation,
                        self.prepared.kind,
                        self.control,
                    )?;
                    let reason = projection.body_reason.as_ref();
                    entries.push(body_loss_notice(unit, reason, &needs, FIELD));
                    missing.extend(needs.resources);
                }
                projection::SCHEMA_LOSS => {
                    let mut needs = projection.input_needs.clone();
                    needs.extend(&projection.output_needs);
                    entries.push(schema_loss_notice("reasonCode", &needs));
                    missing.extend(needs.resources);
                }
                projection::HEADERS_LOSS => {
                    let cookie = projection.cookie_context;
                    let said = match (cookie, projection.other_success_headers) {
                        (None, _) => projection::loss_message(code),
                        (_, Some(_)) => projection::HEADERS_NOT_PROJECTED,
                        (_, None) => projection::COOKIE_NOT_PROJECTED,
                    };
                    let mut message = vec![said];
                    let mut remedy = cookie.and_then(cookie_remedy);
                    if projection.other_success_headers == Some(true) {
                        message.push(projection::HEADERS_STEP);
                        remedy = Some(Remedy::binding_data("/output/header").stated());
                    }
                    message.extend(cookie);
                    let message = message.join(" ");
                    entries.push(notice(FIELD, code, &message, &remedy, Row::new()));
                }
                _ => {
                    let remedy = match *code {
                        projection::DEFAULT_RESPONSE
                        | projection::DEFAULT_ONLY
                        | projection::MEDIA_LOSS
                        | projection::SEQUENCE_LOSS
                        | projection::CALLBACKS_LOSS => None,
                        projection::SERVER_LOSS => Some(Remedy::context("/server/baseUrl")),
                        _ => unreachable!("every projection loss is disclosed"),
                    };
                    let message = projection::loss_message(code);
                    entries.push(notice(FIELD, code, message, &remedy, Row::new()));
                }
            }
        }
        Ok(entries)
    }
    /// Whether the offered operation's input and output equal those of the existing one it
    /// would realize, with the relocated keys the comparisons rely on. `search` says that the
    /// two are only a possible rename.
    fn reuse(&self, existing: &openbindings::Operation, index: usize, search: bool) -> Judged {
        let mut leaves = BTreeSet::new();
        let verdicts = [false, true].map(|output| {
            let offered = self.offered_slot(index, output);
            let held = self.existing_slot(existing, output);
            let (verdict, kept) = if search {
                self.compare_candidate(offered.as_ref(), held.as_ref())
            } else {
                self.compare(offered.as_ref(), held.as_ref())
            };
            leaves.extend(kept);
            verdict
        });
        let verdict = if verdicts.contains(&Verdict::Unassessed) {
            Verdict::Unassessed
        } else if verdicts.iter().all(|v| *v == Verdict::Same) {
            Verdict::Same
        } else {
            Verdict::Different
        };
        (verdict, leaves)
    }
    fn conflict(
        &mut self,
        key: &str,
        existing: &openbindings::Operation,
        index: usize,
    ) -> Result<(), Error> {
        let Some(Ok(projection)) = &self.projections[index] else {
            return Ok(());
        };
        let bytes = projection.input.len() + projection.output.as_ref().map_or(0, String::len);
        self.room(bytes)?;
        let mut offered = Row::from([("input", J::Raw(projection.input.clone()))]);
        if let Some(output) = &projection.output {
            offered.insert("output", J::Raw(output.clone()));
        }
        self.held(
            key,
            "operation-conflict",
            CONFLICT,
            ("operations", existing.key()),
            offered.into(),
        )
    }
    /// A target omitted because the document holds `held`, a kind of entry and its key,
    /// with another shape than the one `offered`.
    fn held(
        &mut self,
        key: &str,
        reason: &str,
        message: &str,
        (kind, held): (&str, &str),
        offered: J,
    ) -> Result<(), Error> {
        let at = crate::request::pointer_token(held);
        let remedy = Remedy::obi_document(format!("/{kind}/{at}"));
        let mut entry = labelled("conflict", reason, message, &remedy, Row::new());
        entry.insert("item", J::Str(format!("operations/{key}")));
        entry.insert("existing", J::Str(format!("{kind}/{at}")));
        entry.insert("offered", offered);
        self.omitted(entry)
    }
    /// A target omitted because a schema it needs is held under the same key with another
    /// shape.
    fn schema_conflict(&mut self, key: &str, schema: &str) -> Result<(), Error> {
        let offered = self
            .relocated
            .get(schema)
            .map(|r| r.schema.clone())
            .unwrap_or_else(|| "{}".into());
        self.room(offered.len())?;
        self.held(
            key,
            "schema-conflict",
            SCHEMA_CONFLICT,
            ("schemas", schema),
            J::Raw(offered),
        )
    }
    fn explained(
        &self,
        unit: &analysis::Unit,
        reason: &str,
        given: Option<&Remedy>,
        omitting: bool,
    ) -> Result<(Message, Remedy, crate::needs::Needs), Error> {
        explained(self.prepared, unit, reason, given, omitting, self.control)
    }
    /// The omission of a target this implementation has no profile or projection for.
    fn omit_profile(
        &mut self,
        key: Option<&str>,
        unit: &analysis::Unit,
        reason: &str,
        given: Option<Remedy>,
    ) -> Result<(), Error> {
        let (message, remedy, needs) = self.explained(unit, reason, given.as_ref(), true)?;
        let missing = needs.resources.iter().cloned();
        self.round.missing_files.extend(missing);
        let details = resource_details(&needs);
        self.omit_with_details(key, reason, &message, unit, remedy, details)
    }

    /// An implementation-unsupported omission of one target, or an exclusion when a kind
    /// rule leaves it out, which names that rule.
    fn omit(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
        remedy: Remedy,
    ) -> Result<(), Error> {
        self.omit_with_details(key, reason, message, unit, remedy, Row::new())
    }
    /// An omission with the evidence for its cause alongside the target.
    fn omit_with_details(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
        remedy: Remedy,
        mut details: Row,
    ) -> Result<(), Error> {
        // A reason several rules decide names the one that applies to this target.
        let excluded = reason::of(reason)
            .rule
            .map(|rule| self.rule(unit, reason, rule));
        if matches!(
            reason,
            "operation-description-unavailable"
                | "response-declaration-unusable"
                | analysis::DECLARATION_UNUSABLE
        ) {
            let at = match described(unit, self.control)? {
                Err(cause) => cause.location().map(|at| at.pointer.clone()),
                Ok(_) => (unit.operation.value().get("$ref")).map(|r| r.location().pointer),
            };
            if let Some(at) = at {
                details.insert("declaration", J::str(&crate::needs::display_pointer(&at)));
            }
        }
        details.insert("target", J::str(&unit.source_ref));
        let class = unit
            .pull_profile()
            .err()
            .filter(|failure| failure.code == reason)
            .and_then(|failure| failure.class)
            .or_else(|| {
                matches!(reason, "request-media-unchosen" | MEDIA_UNUSABLE)
                    .then_some(crate::RefusalClass::Unusable)
            });
        if let Some(class) = class {
            details.insert("class", J::str(class.as_str()));
        }
        let status = if excluded.is_some() && reason != MEDIA_UNUSABLE {
            "excluded"
        } else if class == Some(crate::RefusalClass::Unusable)
            && reason != "security-unimplemented"
            && !details.contains_key("inventory")
            && (reason != "request-media-unchosen"
                || unit
                    .pull_profile()
                    .ok()
                    .and_then(|profile| profile.body.as_ref())
                    .is_some_and(|body| body.sole_malformed))
        {
            "invalid"
        } else {
            "implementation-unsupported"
        };
        let mut entry = labelled(status, reason, message, &remedy, details);
        if let Some(rule) = excluded {
            entry.insert("rule", J::str(rule));
        }
        if let Some(key) = key {
            entry.insert("item", J::Str(format!("operations/{key}")));
            if let Some(existing) = self.interface.operation_identified_by(key) {
                let existing = format!(
                    "operations/{}",
                    crate::request::pointer_token(existing.key())
                );
                entry.insert("existing", J::Str(existing));
            }
        }
        self.omitted(entry)
    }
    /// The rule that leaves `unit` out for `reason`, whose first rule is `first`: of the
    /// rules a reason may come from, the one that applies to the target.
    fn rule(&self, unit: &analysis::Unit, reason: &str, first: &'static str) -> &'static str {
        match (unit.pull_profile(), reason) {
            (Err(failure), _) if failure.code == reason => failure.rule.unwrap_or(first),
            // The 3.0 kind's own rule replaces OA31-084 (OA30-019).
            (_, FORM_PART) if self.prepared.kind == crate::Kind::OpenApi30 => "OA30-019",
            _ => first,
        }
    }
    /// The operation a pull adds for target `index`: the Operation Object's documentation,
    /// the natural input and the output the success responses yield.
    fn operation(&self, index: usize) -> Result<J, Error> {
        let unit = &self.prepared.units[index];
        let Some(Ok(projection)) = &self.projections[index] else {
            return Err(Error::over_results("result-limit"));
        };
        let metadata = &unit.metadata;
        let mut fields = Row::new();
        if let Some(description) = &metadata.description {
            fields.insert("description", J::str(description));
        }
        if unit.deprecated() {
            fields.insert("deprecated", J::Bool(true));
        }
        if let Some(tags) = &metadata.tags {
            fields.insert("tags", J::Arr(tags.iter().map(|t| J::str(t)).collect()));
        }
        for (side, original) in [
            ("input", Some(&projection.input)),
            ("output", projection.output.as_ref()),
        ] {
            if let Some(original) = original {
                let schema = self
                    .offered
                    .at(&format!("/operations/u{index}/{side}"))
                    .expect("projected side");
                let named =
                    renames::named(schema, &self.round.names, &self.round.sides, self.control)?;
                fields.insert(
                    side,
                    J::Raw(named.map_or_else(|| original.clone(), |v| v.text().into_owned())),
                );
            }
        }
        Ok(fields.into())
    }

    /// Account for conflicting evidence before writing any schema proposal. Pairs reached
    /// through another pair's schema are observed once, so cycles do not repeat work.
    fn schema_correspondences(&self) -> Result<renames::Correspondences, Error> {
        let mut matches = self.round.correspondences.borrow().clone();
        let mut pending: Vec<_> = matches.pairs().collect();
        let mut scanned = BTreeSet::new();
        pending.extend(
            self.round
                .reached
                .iter()
                .filter(|key| self.has_schema(key))
                .map(|key| (key.clone(), key.clone())),
        );
        while let Some(pair) = pending.pop() {
            check(self.control)?;
            if !scanned.insert(pair.clone()) {
                continue;
            }
            matches.insert(&pair);
            let (from, to) = &pair;
            let (Some(offered), Some(held)) = (
                self.offer_at(&format!("/schemas/{from}")),
                self.interface.schema(to),
            ) else {
                continue;
            };
            let held = held.json();
            let alignment = self.align_refs(offered.schema().view(), held.view())?;
            pending.extend(alignment.pairs);
        }
        Ok(matches)
    }

    /// A source notice for each distinct loopback server elected by its operations.
    /// The server location changes neither a binding's fidelity nor its judgment.
    fn loopback_servers(&mut self) -> Result<(), Error> {
        let Some(origin) = self.prepared.location_origin.as_deref() else {
            return Ok(());
        };
        if !url::Url::parse(origin).is_ok_and(|url| {
            url.host()
                .is_some_and(|host| !crate::context::loopback_host(host))
        }) {
            return Ok(());
        }
        let mut targets = BTreeMap::<String, Vec<&analysis::Unit>>::new();
        let mut bytes = 0usize;
        for unit in &self.prepared.units {
            check(self.control)?;
            if let Ok(profile) = unit.pull_profile()
                && let Some(base) = crate::server::unasked_loopback(
                    &profile.servers,
                    self.options.limits.target_bytes,
                )
            {
                let group = targets.entry(base);
                if let std::collections::btree_map::Entry::Vacant(entry) = &group {
                    bytes = bytes.saturating_add(entry.key().len());
                }
                bytes = bytes.saturating_add(unit.binding.text().len());
                self.room(bytes)?;
                group.or_default().push(unit);
            }
        }
        if targets.is_empty() {
            return Ok(());
        }

        let mut notices = Vec::new();
        let mut written = 0usize;
        for (base, units) in targets {
            check(self.control)?;
            let scope = match units.as_slice() {
                [one] => {
                    let (path, _) = one.target();
                    format!("{} {path}", one.operation.method().as_str())
                }
                many => format!("{} operations", many.len()),
            };
            let base = crate::needs::display_uri(&base);
            let origin = crate::needs::display_uri(origin);
            let mut message = format!(
                "The only effective server for {scope} is {base}, on this machine, and the description came from {origin}."
            );
            if self.options.caller_base_url {
                message.push_str(CALLER_BASE_URL);
            }
            let operations = J::Arr(
                units
                    .into_iter()
                    .map(|u| J::Raw(u.binding.text().into_owned()))
                    .collect(),
            );
            let details = Row::from([("targets", operations)]);
            let notice = J::from(notice("code", "loopback-server", &message, None, details)).text();
            written = written.saturating_add(notice.len());
            self.room(written)?;
            notices.push(J::Raw(notice));
        }
        self.exists(Row::from([
            ("source", J::str(self.source)),
            ("status", J::str("current")),
            ("notices", J::Arr(notices)),
        ]))
    }

    fn change_outside_uncertain_refs(
        &self,
        offered: &JsonValue,
        held: &SchemaInput,
        alignment: &renames::Alignment<'_>,
    ) -> Result<bool, Error> {
        let (left, right) = alignment.without_uncertain_refs(
            offered.view(),
            held.schema().view(),
            &self.round.sides,
            self.control,
        )?;
        let left = left.unwrap_or_else(|| offered.clone());
        let left = self.offered_context.schema(left);
        let right = right.map(|schema| self.original.schema(schema));
        Ok(self
            .compare_accounting(
                Some(&left),
                right.as_ref().or(Some(held)),
                &BTreeSet::from([String::new()]),
                &ComparisonLimits::default(),
                self.control,
            )
            .0
            == Verdict::Different)
    }

    fn schema_entries(
        &mut self,
        matches: &renames::Correspondences,
    ) -> Result<Vec<SchemaEntry>, Error> {
        // An existing schema is listed once, at the name its dependent references use.
        let mut work: Vec<_> = self
            .round
            .reached
            .iter()
            .map(|key| (key.clone(), key.clone()))
            .collect();
        work.extend(self.round.active_renames.borrow().iter().cloned());
        // A shared named schema must satisfy substitution on every side it serves.
        // Traverse each reference graph once per direction, including nested schemas.
        let projections = || {
            self.projections
                .iter()
                .filter_map(|p| p.as_ref()?.as_ref().ok())
        };
        let inputs = projection::closure(
            projections().flat_map(|p| p.input_refs.iter().cloned()),
            &self.relocated,
        );
        let outputs = projection::closure(
            projections().flat_map(|p| p.output_refs.iter().cloned()),
            &self.relocated,
        );
        let mut reversed = None;
        let mut listed = BTreeSet::new();
        let mut schemas = Vec::new();
        while let Some((from, to)) = work.pop() {
            check(self.control)?;
            let (Some(relocated), Some(old_schema)) =
                (self.relocated.get(&from), self.interface.schema(&to))
            else {
                continue;
            };
            if !listed.insert(to.clone()) {
                continue;
            }
            let same_named = (from == to).then(|| self.schema_verdict(&from));
            if matches.ambiguous(&from, &to)
                && !same_named
                    .as_ref()
                    .is_some_and(|(verdict, _)| *verdict == Verdict::Same)
            {
                let message = matches.message(&from, &to);
                schemas.push((
                    from,
                    to,
                    unassessed(
                        renames::AMBIGUOUS,
                        &message,
                        &Remedy::obi_document("/schemas").stated(),
                    ),
                ));
                continue;
            }
            let offered = self
                .offer_at(&format!("/schemas/{from}"))
                .expect("relocated schema");
            let held = self.original.schema(old_schema.json());
            let judged = same_named.unwrap_or_else(|| self.compare(Some(&offered), Some(&held)));
            let mut compared = self.compare_names(offered.schema(), &held, judged, true)?;
            work.extend(compared.pairs.iter().cloned());
            if let Some(message) = &compared.uncertain {
                let remedy = Remedy::obi_document("/schemas").stated();
                let entry = unassessed(renames::AMBIGUOUS, message, &remedy);
                schemas.push((from, to, entry));
                continue;
            }
            work.extend(compared.leaves.iter().map(|key| (key.clone(), key.clone())));
            let at = format!("/schemas/{}", crate::request::pointer_token(&to));
            compared.change_behind(self.changed_sites.contains(&at));
            let mut entry = match compared.verdict {
                Verdict::Different if relocated.unread => unassessed(
                    "schema-contract-not-projected",
                    &relocated.needs.sentence().unwrap_or_else(|| {
                        "Pull cannot represent all constraints of the held schema.".into()
                    }),
                    &Remedy::implementation("the declared schema constraints"),
                ),
                Verdict::Same => Row::from([("status", J::str("current"))]),
                Verdict::Unassessed => unassessed(
                    "comparison-unavailable",
                    COMPARISON,
                    &Remedy::implementation("comparison of the held and offered schemas"),
                ),
                Verdict::Different => {
                    let (schema, refs) = self.proposed(&compared, offered.schema())?;
                    let mut change = Change::Dangerous;
                    let omits = self.changed_omits([from.clone()]);
                    for (output, uses) in [(false, &inputs), (true, &outputs)] {
                        if uses.contains(&from) {
                            let omits = output && omits;
                            change =
                                change.max(self.schema_change(output, &held, &offered, omits)?);
                        }
                    }
                    if change == Change::Breaking
                        && matches!(
                            self.prepared.kind,
                            crate::Kind::OpenApi31 | crate::Kind::OpenApi32
                        )
                        && inputs.contains(&from)
                        && !outputs.contains(&from)
                        && only_adds_required(old_schema.json().view(), schema.view())
                    {
                        if reversed.is_none() {
                            reversed = Some(self.reversed_input_leaves()?);
                        }
                        if reversed.as_ref().is_some_and(|names| names.contains(&at)) {
                            change = Change::Dangerous;
                        }
                    }
                    let message = schema_differences(
                        "The proposed schema",
                        &old_schema,
                        schema.view(),
                        self.control,
                    );
                    self.room(schema.text().len())?;
                    let proposal = Row::from([("schema", J::Raw(schema.text().into_owned()))]);
                    let reached = projection::closure(refs.iter().cloned(), &self.relocated);
                    work.extend(reached.into_iter().map(|key| (key.clone(), key)));
                    self.round.needed.extend(refs);
                    Row::from([
                        ("status", J::str("stale")),
                        ("change", J::str(change.label())),
                        ("proposal", proposal.into()),
                        ("message", J::Str(message)),
                    ])
                }
            };
            if relocated.needs.omitted_constraint {
                let notice = schema_loss_notice("code", &relocated.needs);
                entry.insert("notices", rows(vec![notice]));
            }
            schemas.push((from, to, entry));
        }
        Ok(schemas)
    }

    /// Each schema the document lacks that an added operation or a proposal the guards left
    /// reaches, as written: one that only a keyword left out refers to is not needed. A schema
    /// the document holds is followed only into its own proposal.
    fn added_schemas(&self) -> Result<BTreeMap<String, J>, Error> {
        let mut pending = self.round.needed.clone();
        for row in &self.round.existing {
            if !row.contains(r#""proposal":"#) {
                continue;
            }
            let row =
                JsonValue::parse_with_limits(row, crate::admitted_json_limits()).map_err(limit)?;
            let proposal = row.get("proposal");
            let sides = ["input", "output"].map(|side| proposal?.get(side));
            pending.extend(self.refs(sides.into_iter().flatten())?);
        }
        let mut added = BTreeMap::new();
        while let Some(key) = pending.pop_first() {
            if added.contains_key(&key) || self.has_schema(&key) {
                continue;
            }
            let Some(relocated) = self.relocated.get(&key) else {
                continue;
            };
            let schema = self
                .offered
                .at(&format!("/schemas/{key}"))
                .expect("relocated schema");
            let named = renames::named(schema, &self.round.names, &self.round.sides, self.control)?;
            let mut refs = self.refs([schema])?;
            refs.retain(|key| !self.round.names.contains_key(key));
            pending.extend(refs);
            let text = named.map_or_else(|| relocated.schema.clone(), |v| v.text().into_owned());
            added.insert(key, J::Raw(text));
        }
        Ok(added)
    }

    fn finish(
        mut self,
        mut schemas: Vec<SchemaEntry>,
        added_schemas: BTreeMap<String, J>,
        limit: usize,
    ) -> Result<PullResult, Error> {
        self.loopback_servers()?;
        schemas.sort_by(|a, b| a.1.cmp(&b.1));
        for (_, key, mut entry) in schemas {
            entry.insert("schema", J::Str(key));
            self.exists(entry)?;
        }
        let root = self.prepared.document.root();
        let paths = root.get("paths");
        let bound = (self.interface.bindings().into_iter().flatten())
            .any(|binding| binding.source_key() == self.source);
        let mut unread = crate::unread::Unread::default();
        unread.paths(paths.as_ref(), bound);
        unread.root(&root);
        for (path, item) in paths.iter().flat_map(|p| p.members().into_iter().flatten()) {
            check(self.control)?;
            if !path.starts_with('/') {
                unread.key(path);
                continue;
            }
            let Some(needs) = crate::needs::path_item(&self.prepared.document, &item) else {
                if let Some(fault) =
                    crate::needs::malformed_path_item(&self.prepared.document, &item)
                {
                    let message = message!(
                        "Pull left out the path {:?} because its reference is malformed: {}",
                        path,
                        fault.cause
                    );
                    let pointer = item.location().pointer;
                    let details = Row::from([
                        ("path", J::str(path)),
                        ("declaration", J::Str(format!("{pointer}/$ref"))),
                        ("target", J::Str(pointer)),
                        ("class", J::str("unusable")),
                    ]);
                    self.omitted(labelled(
                        "invalid",
                        "path-item-reference-malformed",
                        &message,
                        &fault.remedy,
                        details,
                    ))?;
                } else {
                    unread.path_item(&self.prepared.document, self.prepared.kind, path, &item);
                }
                continue;
            };
            let Some(uri) = needs.resources.first() else {
                continue;
            };
            let remedy = Remedy::resource(uri);
            let mut details = resource_details(&needs);
            details.insert("path", J::str(path));
            details.insert("target", J::Str(item.location().pointer));
            let reference = item.get("$ref").expect("Path Item reference");
            details.insert("declaration", J::Str(reference.location().pointer));
            let message = format!(
                "Pull could not read the Path Item at {}. {}",
                crate::stop::quoted(path),
                needs.sentence().unwrap_or_default()
            );
            self.round.missing_files.extend(needs.resources);
            self.omitted(labelled(
                "implementation-unsupported",
                crate::needs::PATH_ITEM_RESOURCE_MISSING,
                &message,
                &remedy,
                details,
            ))?;
        }
        if self.prepared.kind == crate::Kind::OpenApi32 {
            for (path, raw) in paths.iter().flat_map(|p| p.members().into_iter().flatten()) {
                if raw.get("additionalOperations").is_none() && raw.get("$ref").is_none() {
                    continue;
                }
                check(self.control)?;
                let pointer = format!("/paths/{}", crate::request::pointer_token(path));
                let Ok(item) = self
                    .prepared
                    .document
                    .protocol_at(
                        &pointer,
                        dynamic_openapi_client::graph::ReferenceKind::PathItem,
                    )
                    .and_then(|site| self.prepared.document.resolve_protocol(&site))
                else {
                    continue;
                };
                for layer in item.chain {
                    let Some(methods) = layer.get("additionalOperations") else {
                        continue;
                    };
                    for (name, operation) in methods.members().into_iter().flatten() {
                        let (code, message) =
                            match dynamic_openapi_client::inspect::Method::from_token(name) {
                                Ok(dynamic_openapi_client::inspect::Method::Extension(_))
                                    if operation.members().is_some() =>
                                {
                                    continue;
                                }
                                Ok(dynamic_openapi_client::inspect::Method::Extension(_)) => (
                                    "additional-operation-unusable",
                                    format!(
                                        "The additional method {} must declare an Operation Object (OA32-013).",
                                        crate::stop::quoted(name)
                                    ),
                                ),
                                Ok(_) => (
                                    "additional-method-reserved",
                                    format!(
                                        "The additional method {} belongs to the fixed Path Item field {} (OA32-013).",
                                        crate::stop::quoted(name),
                                        crate::stop::quoted(&name.to_ascii_lowercase())
                                    ),
                                ),
                                Err(_) => (
                                    "additional-method-malformed",
                                    format!(
                                        "The additional method {} is not an HTTP method token (OA32-013).",
                                        crate::stop::quoted(name)
                                    ),
                                ),
                            };
                        let remedy = Remedy::description(operation.location().pointer);
                        let target = format!(
                            "{pointer}/additionalOperations/{}",
                            crate::request::pointer_token(name)
                        );
                        let details =
                            Row::from([("target", J::Str(target)), ("class", J::str("unusable"))]);
                        self.omitted(labelled("invalid", code, &message, &remedy, details))?;
                    }
                }
            }
        }
        for name in &self.prepared.webhooks {
            let target = format!("/webhooks/{}", crate::request::pointer_token(name));
            let remedy = Remedy::description("/paths").stated();
            let message = format!(
                "The webhook {} is not a Paths operation, so no binding can name it (OA31-025).",
                crate::stop::quoted(name)
            );
            let details = Row::from([("target", J::Str(target))]);
            let mut entry = labelled("excluded", "webhook-excluded", &message, &remedy, details);
            entry.insert("rule", J::str(WEBHOOK_RULE));
            self.omitted(entry)?;
        }
        let mut additions = Row::new();
        let operations: BTreeMap<_, _> = std::mem::take(&mut self.round.operations)
            .into_iter()
            .map(|(key, (_, operation))| (key, operation))
            .collect();
        for (name, entries) in [
            ("operations", operations),
            ("schemas", added_schemas),
            ("bindings", std::mem::take(&mut self.round.bindings)),
        ] {
            if !entries.is_empty() {
                additions.insert(name, entries.into());
            }
        }
        let additions = J::from(additions).text();
        if additions.len() > limit {
            return Err(Error::over_results("pull-result-limit"));
        }
        let exhaustive =
            self.prepared.exhaustive && self.round.missing_files.is_empty() && unread.none();
        let limitation = if exhaustive {
            None
        } else {
            let limitation = limitation(self.prepared, &self.round.missing_files, &unread);
            Some(self.charge(limitation)?)
        };
        let written = |entries: Vec<String>| J::Arr(entries.into_iter().map(J::Raw).collect());
        let mut report = Row::from([
            ("exhaustive", J::Bool(exhaustive)),
            ("added", written(self.round.added)),
            ("existing", written(self.round.existing)),
            ("omitted", written(self.round.omitted)),
        ]);
        if let Some(limitation) = limitation {
            report.insert("limitation", J::Raw(limitation));
        }
        // Entries were charged as they were written, so building stops early; the whole
        // encoded report, with its keys, arrays and separators, is held to the budget too.
        let report = J::from(report).text();
        if report.len() > limit {
            return Err(Error::over_results("pull-report-limit"));
        }
        let result = J::from(Row::from([
            ("additions", J::Raw(additions)),
            ("report", J::Raw(report)),
        ]));
        // The only parse of the result; every part above was encoded once.
        JsonValue::parse_owned_with_limits(
            result.text().into_bytes(),
            self.options.document_json_limits.unwrap_or_default(),
        )
        .ok()
        .and_then(|result| PullResult::from_json(result).ok())
        .ok_or_else(|| Error::over_results("result-limit"))
    }
}

/// What a report, and a call's refusal, says of a target this implementation has no profile
/// or projection for: what the target's declarations show of it, such as the parameter a
/// list holds twice, the request media or form at fault, or the client's own diagnostic for
/// a target it cannot describe, else the reason's own sentence ([`reason::Reason::said`]);
/// then what the declarations it depends on need that this implementation was not given.
/// The remedy supplies the first missing resource, or is `given`, or the reason's own.
pub(crate) fn explained(
    prepared: &analysis::Prepared,
    unit: &analysis::Unit,
    reason: &str,
    given: Option<&Remedy>,
    omitting: bool,
    control: &CancellationToken,
) -> Result<(Message, Remedy, crate::needs::Needs), Error> {
    let caller_base =
        reason == crate::server::URL_UNUSABLE && !omitting && prepared.caller_base_url;
    // An unusable response media key or base path is the declaration's own, whatever else
    // is missing.
    let needs = if matches!(
        reason,
        "response-media-key-unusable" | crate::server::BASE_PATH_UNUSABLE
    ) {
        Default::default()
    } else {
        crate::needs::of_target(&prepared.document, &unit.operation, prepared.kind, control)?
    };
    let remedy = match (needs.resources.first(), given) {
        (Some(uri), _) => Remedy::resource(uri),
        (None, Some(given)) => given.clone(),
        (None, None) if caller_base => Remedy::context("/server/baseUrl"),
        (None, None) => profile_remedy(unit, reason, control)?,
    };
    let failure = unit
        .pull_profile()
        .err()
        .filter(|failure| failure.code == reason);
    // What the profile says in full is the cause, unless a file that was not supplied comes first.
    // No file cures what this implementation did not read, so that is said before the file.
    let whole = failure.filter(|failure| failure.complete);
    if reason == "operation-description-unavailable"
        && let Some(failure) = whole
        && let Some(said) = &failure.message
        && let Some(own) = &failure.remedy
        && own.kind() == "implementation"
        && let Some(uri) = needs.resources.first()
    {
        let mut message = Message::clone(said);
        message.push(&message!(
            " The operation also needs {:?}, which the source did not supply (OA31-016, OA31-020).",
            crate::needs::display_uri(uri)
        ));
        return Ok((message, remedy, needs));
    }
    let told = needs.resources.is_empty() && whole.is_some();
    if reason == "operation-description-unavailable"
        && !told
        && let Some(cause) = needs.sentence()
    {
        return Ok((cause, remedy, needs));
    }
    let mut message = failure
        .and_then(|failure| failure.message.as_deref())
        .cloned()
        .unwrap_or_else(|| Message::from(reason::of(reason).said()));
    if whole.is_some() {
        return Ok((message, remedy, needs));
    }
    // The request media or form at fault, by the target's profile.
    if let Ok(profile) = unit.pull_profile()
        && let Some(body) = &profile.body
    {
        if let Some(issue) = body
            .form_schema_issue(None)
            .filter(|issue| issue.reason == reason)
        {
            return Ok((issue.message.clone(), remedy, needs));
        }
        let said = match reason {
            BODY_DIALECT
            | FORM_ENCODING
            | FORM_CONTENT_TYPE
            | FORM_PART
            | projection::FORM_UNIMPLEMENTED => body
                .form_defect(None, None)
                .map(|defect| defect.sentence)
                .or_else(|| Some(body.form_unprojected(None, None)?.0)),
            CHARSET_UNSENDABLE => body.unsendable_charset().map(|key| {
                message!(
                    "The required request body declares only text in a charset that cannot be sent, such as {:?} (OA31-074).",
                    key
                )
            }),
            "request-media-unchosen" | MEDIA_UNUSABLE => Some(body.unchosen(None)),
            "request-media-unimplemented" => Some(message!(
                "The request body declares {}, and this implementation cannot read every one.",
                body.keys()
            )),
            _ => None,
        };
        message = said.unwrap_or(message);
    }
    if let Some(sentence) = needs.sentence() {
        message.push_str(" ");
        message.push(&sentence);
    }
    Ok((message, remedy, needs))
}

/// The rule of the kinds that leaves webhooks out of the targets; the 3.0 kind
/// incorporates it.
const WEBHOOK_RULE: &str = "OA31-025";

/// The client's description of a target, or why it has none. A cancelled call ends inside it.
fn described(
    unit: &analysis::Unit,
    control: &CancellationToken,
) -> Result<
    Result<
        dynamic_openapi_client::inspect::EffectiveOperationDescription,
        dynamic_openapi_client::Diagnostic,
    >,
    Error,
> {
    let (cancellation, _relay) = crate::relay(control);
    match (unit.operation).describe_with_cancellation(&cancellation) {
        Err(error) if error.code() == dynamic_openapi_client::diagnostics::Code::Cancelled => {
            Err(Error::cancelled())
        }
        described => Ok(described),
    }
}

/// The declaration or setting that a refusal about this target asks the reader to change.
/// `Err` only when the call is cancelled.
pub(crate) fn profile_remedy(
    unit: &analysis::Unit,
    reason: &str,
    control: &CancellationToken,
) -> Result<Remedy, Error> {
    if let Ok(profile) = unit.pull_profile()
        && let Some(body) = &profile.body
    {
        if let Some(issue) = body
            .form_schema_issue(None)
            .filter(|issue| issue.reason == reason)
        {
            return Ok(issue.remedy.clone());
        }
        if matches!(
            reason,
            FORM_CONTENT_TYPE | FORM_PART | FORM_ENCODING | BODY_DIALECT
        ) && let Some(defect) = body.form_defect(None, None)
        {
            return Ok(defect.remedy);
        }
    }
    if let Some(remedy) = unit
        .pull_profile()
        .err()
        .filter(|failure| failure.code == reason)
        .and_then(|failure| failure.remedy.as_deref())
    {
        return Ok(remedy.clone());
    }
    use reason::Place::{Description, Implementation};
    Ok(match (reason, &reason::of(reason).at) {
        (analysis::QUERY_BODY_EXCLUDED, _) => Remedy::description(format!(
            "{}/requestBody",
            unit.operation.value().location().pointer
        ))
        .stated(),
        ("request-media-unchosen", _) => Remedy::binding_data("/media").stated(),
        (_, Some(Implementation(what))) => Remedy::implementation(*what),
        (_, Some(Description(".."))) => {
            let path_item = unit.source_ref.rsplit_once('/').map_or("", |(at, _)| at);
            Remedy::description(path_item.to_owned())
        }
        (_, Some(Description(at))) => Remedy::description(format!("{}{at}", unit.source_ref)),
        (_, None) => {
            let described = described(unit, control)?.err();
            let at = described.as_ref().and_then(|cause| cause.location());
            Remedy::description(at.map_or(&unit.source_ref, |at| &at.pointer).clone())
        }
    })
}

/// What a stale binding's entry says changed, naming each part the proposal carries: the
/// binding data's members and member map slots, the members the operation's input or output
/// gains, loses or changes and what it now requires, and an output removed. [`STALE`] when
/// nothing more specific can be said.
fn stale_said(
    raw: JsonRef<'_>,
    operation: &openbindings::Operation,
    proposal: &Proposal,
    identity: targets::Identity,
    remove_selector: bool,
    control: &dyn WorkControl,
) -> String {
    let mut said = Vec::new();
    if let Some(new) = &proposal.data {
        said.push(data_changes(raw, new.view(), identity));
        for place in ["partMedia", QUERY_PART_MEDIA] {
            for (name, choice) in part_entries(raw.get(place)) {
                if part_choice(new.get(place), &name) != Some(choice) {
                    let was = match choice.media().filter(|_| !choice.nested()) {
                        Some(media) => crate::stop::quoted(&media),
                        None => choice.text().into_owned(),
                    };
                    said.push(format!(
                        "The previous {place} choice for {} was {was}.",
                        crate::stop::quoted(&name),
                    ));
                }
            }
        }
        if remove_selector
            && let Some(selected) = raw.get("responseMedia").and_then(|s| s.as_str())
            && new.get("responseMedia").is_none()
        {
            said.push(format!(
                "Every success media type gives the same output, so pull proposes removing responseMedia {}.",
                crate::stop::quoted(&selected)
            ));
        }
        if let Some(selected) = new.get("responseMedia").and_then(|s| s.as_str())
            && raw.get("responseMedia").and_then(|s| s.as_str()).as_deref()
                != Some(selected.as_ref())
        {
            said.push(format!(
                "Pull proposes responseMedia {} (OA31-105).",
                crate::stop::quoted(&selected)
            ));
        }
    }
    for (side, schema, existing) in [
        ("input", &proposal.sides[0], operation.input()),
        ("output", &proposal.sides[1], operation.output()),
    ] {
        if let Some(new) = schema {
            said.push(schema_changes(side, existing.as_ref(), new.view(), control));
        }
    }
    if proposal.remove_output {
        said.push(
            "The source now declares no success value, so the operation's output would be removed."
                .to_owned(),
        );
    }
    if said.is_empty() {
        STALE.to_owned()
    } else {
        said.join(" ")
    }
}

/// Names quoted and joined for a report: at most six, then how many more.
fn listed(names: &[String]) -> String {
    const SHOWN: usize = 6;
    let shown: Vec<String> = names
        .iter()
        .take(SHOWN)
        .map(|n| crate::stop::quoted(n))
        .collect();
    let mut out = match shown.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    };
    if names.len() > SHOWN {
        out.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    out
}

/// What changes between a binding's data and the data a pull proposes: its members, and its
/// member map's slots by location and parameter name.
fn data_changes(old: JsonRef<'_>, new: JsonRef<'_>, identity: targets::Identity) -> String {
    let same = |a: Option<JsonRef<'_>>, b: Option<JsonRef<'_>>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.to_owned().semantic_eq(&b.to_owned()) == Some(true),
        _ => false,
    };
    let mut sentences: Vec<_> = targets::move_message(old, new, identity)
        .into_iter()
        .collect();
    let mut parts = Vec::new();
    let members: Vec<String> = CHOICES
        .into_iter()
        .chain([QUERY_ENCODED])
        .filter(|m| !same(old.get(m), new.get(m)))
        .map(str::to_owned)
        .collect();
    if !members.is_empty() {
        parts.push(format!("its {}", listed(&members).replace('"', "")));
    }
    let (old_map, new_map) = (old.get("input"), new.get("input"));
    let mut added = Vec::new();
    let mut dropped = Vec::new();
    let mut changed = Vec::new();
    for location in [
        "path",
        "query",
        "header",
        "cookie",
        FORM_DATA,
        FILE_NAMES,
        PART_HEADERS,
    ] {
        let slots = |map: Option<JsonRef<'_>>| -> Vec<(String, JsonValue)> {
            map.and_then(|m| m.get(location))
                .and_then(|l| l.members())
                .into_iter()
                .flatten()
                .filter_map(|slot| Some((slot.name.as_str()?.into_owned(), slot.value.to_owned())))
                .collect()
        };
        let (before, after) = (slots(old_map), slots(new_map));
        for (name, value) in &after {
            match before.iter().find(|(n, _)| n == name) {
                None => added.push(format!("{location} {name}")),
                Some((_, was)) if was.semantic_eq(value) != Some(true) => {
                    changed.push(format!("{location} {name}"));
                }
                Some(_) => {}
            }
        }
        for (name, _) in &before {
            if !after.iter().any(|(n, _)| n == name) {
                dropped.push(format!("{location} {name}"));
            }
        }
    }
    match (
        old_map.and_then(|m| m.get("body")),
        new_map.and_then(|m| m.get("body")),
    ) {
        (None, Some(_)) => added.push("body".to_owned()),
        (Some(_), None) => dropped.push("body".to_owned()),
        (Some(a), Some(b)) if !same(Some(a), Some(b)) => changed.push("body".to_owned()),
        _ => {}
    }
    for (verb, slots) in [("adds", &added), ("drops", &dropped), ("changes", &changed)] {
        if !slots.is_empty() {
            parts.push(format!(
                "{verb} the member map slot{} {}",
                if slots.len() == 1 { "" } else { "s" },
                listed(slots)
            ));
        }
    }
    if parts.is_empty() {
        if sentences.is_empty() {
            return "The binding's data differs from what pull now writes.".to_owned();
        }
        return sentences.join(" ");
    }
    let first = parts.remove(0);
    let lead = if first.starts_with("its ") {
        format!("The binding's data changes {first}")
    } else {
        format!("The binding's data {first}")
    };
    sentences.push(if parts.is_empty() {
        format!("{lead}.")
    } else {
        format!("{lead}, and {}.", parts.join(", and "))
    });
    sentences.join(" ")
}

/// What changes between an operation's input or output (`side`) and the schema a pull
/// proposes: the members its object schema gains, loses or changes, and the members it now
/// requires or no longer requires. Other differences name the changed keyword.
fn schema_changes(
    side: &str,
    old: Option<&openbindings::Schema>,
    new: JsonRef<'_>,
    control: &dyn WorkControl,
) -> String {
    let Some(old) = old else {
        return format!("The operation gains an {side}.");
    };
    schema_differences(&format!("The operation's {side}"), old, new, control)
}

fn body_loss_notice(
    unit: &analysis::Unit,
    reason: Option<&(String, Option<Remedy>)>,
    needs: &crate::needs::Needs,
    field: &'static str,
) -> Row {
    let message = if let Some(cause) = needs.sentence() {
        cause.into()
    } else if let Some((reason, _)) = reason {
        format!("{reason} Pull leaves the optional body out.")
    } else {
        projection::loss_message(projection::BODY_LOSS).to_owned()
    };
    let remedy = needs.remedy().or_else(|| {
        let body = unit.pull_profile().ok()?.body.as_ref()?;
        body.form_schema_issue(None)
            .map(|issue| issue.remedy.clone())
            .or_else(|| body.form_defect(None, None).map(|defect| defect.remedy))
            .or_else(|| body.faulty().then(|| unit.body_content()))
            // Where the kind leaves the declared body out, nothing in the description is wrong.
            .or_else(|| reason?.1.clone())
    });
    notice(
        field,
        projection::BODY_LOSS,
        &message,
        &remedy,
        needs_details(needs),
    )
}

/// Constraints of the source's schemas that the operation does not check, and the
/// resources behind them.
fn schema_loss_notice(field: &'static str, needs: &crate::needs::Needs) -> Row {
    let code = if needs.resources.is_empty() {
        projection::SCHEMA_LOSS
    } else {
        "referenced-resource-missing"
    };
    let message = needs
        .sentence()
        .unwrap_or_else(|| projection::loss_message(projection::SCHEMA_LOSS).into());
    let omitted = needs.resources.is_empty() && needs.omitted_constraint;
    let remedy = (!omitted || needs.pointer().is_none()).then(|| {
        needs
            .remedy()
            .unwrap_or_else(|| Remedy::implementation("projection of the omitted schema"))
    });
    notice(field, code, &message, &remedy, needs_details(needs))
}

/// What a call through the pulled binding does with a form member sent as octets.
fn octets_message(name: &str, urlencoded: bool) -> String {
    format!(
        "The form member {} takes canonical Base64 and sends {}. Its other schema constraints are left out.",
        crate::stop::quoted(name),
        if urlencoded {
            "the Base64 text (OA31-085, OA30-020)"
        } else {
            "the decoded octets (OA31-073)"
        }
    )
}

fn deprecation_notice(unit: &analysis::Unit, include_target: bool) -> Row {
    let (path, _) = unit.target();
    let method = unit.operation.method();
    let message = format!("The source marks {} {path} deprecated.", method.as_str());
    let mut row = notice("code", "deprecated-operation", &message, None, Row::new());
    if include_target {
        row.insert("details", J::Raw(unit.binding.text().into_owned()));
    }
    row
}

/// Report JSON Pointers relative to the two schemas. Keep the changed required
/// names beside their keyword. The stack visits only corresponding objects.
fn schema_differences(
    subject: &str,
    schema: &openbindings::Schema,
    new: JsonRef<'_>,
    control: &dyn WorkControl,
) -> String {
    let old = schema.json();
    let inventory = std::cell::OnceCell::new();
    let schema_position = |path: &str| {
        path.is_empty()
            || inventory
                .get_or_init(|| {
                    schema
                        .environment(&Default::default(), &Default::default(), control)
                        .ok()
                        .map(|e| e.root())
                })
                .as_ref()
                .is_some_and(|root| path.parse().is_ok_and(|p| root.subschema_at(&p).is_ok()))
    };
    let mut work = vec![(String::new(), Some(old.view()), Some(new))];
    let mut changes = Vec::new();
    let mut removed_nullable = false;
    while let Some((path, old, new)) = work.pop() {
        if changes.len() > 6 {
            break;
        }
        match (old, new) {
            (Some(a), Some(b)) if a.text() == b.text() => {}
            (None, Some(b)) if path.ends_with("/properties") && b.kind() == JsonKind::Object => {
                for m in b.members().into_iter().flatten().take(7) {
                    if let Some(name) = m.name.as_str() {
                        changes.push(format!(
                            "adds {}",
                            crate::needs::quoted_pointer(&format!(
                                "{path}/{}",
                                name.replace('~', "~0").replace('/', "~1")
                            ))
                        ));
                    }
                }
            }
            (Some(a), Some(b)) if a.kind() == JsonKind::Object && b.kind() == JsonKind::Object => {
                let keys: BTreeSet<_> = [a, b]
                    .into_iter()
                    .flat_map(|v| v.members().into_iter().flatten())
                    .filter_map(|m| m.name.as_str())
                    .collect();
                for key in keys.into_iter().rev() {
                    // Apply carries an old annotation at a surviving schema object.
                    // In a properties map or a literal the same spelling is data.
                    if (through::annotation(&key) || matches!(&*key, "$schema" | "discriminator"))
                        && a.get(&key).is_some()
                        && schema_position(&path)
                    {
                        continue;
                    }
                    let token = key.replace('~', "~0").replace('/', "~1");
                    work.push((format!("{path}/{token}"), a.get(&key), b.get(&key)));
                }
            }
            (a, b)
                if path.ends_with("/required")
                    && a.into_iter().chain(b).all(|v| v.kind() == JsonKind::Array) =>
            {
                let names = |v: Option<JsonRef<'_>>| {
                    v.and_then(|r| r.elements())
                        .into_iter()
                        .flatten()
                        .filter_map(|n| n.as_str().map(Cow::into_owned))
                        .collect::<BTreeSet<_>>()
                };
                let (was, now) = (names(a), names(b));
                for (verb, names) in [
                    (
                        "requires",
                        now.difference(&was).cloned().collect::<Vec<_>>(),
                    ),
                    ("releases", was.difference(&now).cloned().collect()),
                ] {
                    if !names.is_empty() {
                        changes.push(format!(
                            "{verb} {} at {}",
                            listed(&names),
                            crate::needs::quoted_pointer(&path)
                        ));
                    }
                }
            }
            (Some(a), Some(b))
                if ["allOf", "oneOf", "anyOf", "prefixItems"]
                    .contains(&path.rsplit('/').next().unwrap_or(""))
                    && a.kind() == JsonKind::Array
                    && b.kind() == JsonKind::Array =>
            {
                let before: Vec<_> = a.elements().into_iter().flatten().collect();
                let after: Vec<_> = b.elements().into_iter().flatten().collect();
                for i in (0..before.len().max(after.len())).rev() {
                    work.push((
                        format!("{path}/{i}"),
                        before.get(i).copied(),
                        after.get(i).copied(),
                    ));
                }
            }
            (Some(a), Some(b)) if a.to_owned().semantic_eq(&b.to_owned()) == Some(true) => {}
            (a, b) => {
                let verb = if a.is_none() {
                    "adds"
                } else if b.is_none() {
                    "removes"
                } else {
                    "changes"
                };
                if b.is_none()
                    && changes.len() < 6
                    && let Some(parent) = path.strip_suffix("/nullable")
                    && schema_position(parent)
                {
                    removed_nullable = true;
                }
                changes.push(format!(
                    "{verb} {}",
                    if path.is_empty() {
                        "the root schema".into()
                    } else {
                        crate::needs::quoted_pointer(&path)
                    }
                ));
            }
        }
    }
    if changes.is_empty() {
        return format!("{subject} differs from the existing schema.");
    }
    let mut message = if changes.len() > 6 {
        format!(
            "{subject} {} and has other differences.",
            changes[..6].join(", ")
        )
    } else {
        format!("{subject} {}.", changes.join(", "))
    };
    if removed_nullable {
        message.push_str(r#" "nullable" is not a JSON Schema keyword and has no effect here."#);
    }
    message
}

/// Whether a member map is one pull writes for some state of the target: `body` names
/// `payload`, and each parameter slot names the parameter's own name, qualified by its
/// location (`query_id`, `query_id_2`) or not, or is a constant pull could have written.
/// Pull writes a constant only for a required parameter whose schema admits one value, so
/// a constant slot is pull's only where pull writes a constant for that parameter now, of
/// whatever value, or where the target no longer declares the parameter, so the slot goes
/// whoever wrote it. Any other constant may be an author's restriction of the request,
/// whose ownership pull cannot establish: the map is then the author's, and kept.
fn generated_map(map: JsonRef<'_>, projection: &Projection, profile: &analysis::Profile) -> bool {
    generated_but(map, projection, profile, false)
}

/// [`generated_map`], where a `renamed` path slot can also keep the member name it had before
/// the source renamed its parameter, as pull's own proposal leaves it.
fn generated_but(
    map: JsonRef<'_>,
    projection: &Projection,
    profile: &analysis::Profile,
    renamed: bool,
) -> bool {
    let projected = projection.data.get("input");
    if projected
        .is_some_and(|projected| map.to_owned().semantic_eq(&projected.to_owned()) == Some(true))
    {
        return true;
    }
    let Some(members) = map.members() else {
        return false;
    };
    members.into_iter().all(|member| {
        let Some(location) = member.name.as_str() else {
            return false;
        };
        if location == "body" {
            return member.value.as_str().as_deref() == Some(PAYLOAD_MEMBER);
        }
        // Pull writes no slot for a file name or a part's headers, so a map holding one is the
        // author's.
        if location == FILE_NAMES || location == PART_HEADERS {
            return false;
        }
        member.value.members().is_some_and(|mut slots| {
            slots.all(|slot| {
                let Some(name) = slot.name.as_str() else {
                    return false;
                };
                // Pull writes no slot for a Swagger 2.0 `Content-Type` parameter that a body
                // fills, so a map holding one is the author's, kept for review and not
                // rewritten, whether or not the source still declares the parameter.
                if profile.kind == crate::Kind::Swagger20
                    && location == "header"
                    && name.eq_ignore_ascii_case(crate::content_type::FIELD)
                    && projected_slot(projected, &location, &name).is_none()
                {
                    return false;
                }
                if slot.value.kind() == JsonKind::Object {
                    return slot.value.get("const").is_some()
                        && match projected_slot(projected, &location, &name) {
                            Some(written) => written.kind() == JsonKind::Object,
                            None => !profile.declares(&location, &name),
                        };
                }
                let Some(member) = slot.value.as_str() else {
                    return false;
                };
                let qualified = format!("{location}_{name}");
                member == name
                    || renamed && location == "path"
                    || member == qualified
                    || member.strip_prefix(&qualified).is_some_and(|rest| {
                        rest.strip_prefix('_')
                            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                    })
            })
        })
    })
}

/// The slot a projected member map writes for the parameter `name` in `location`, a
/// header's name compared ignoring ASCII case.
fn projected_slot<'v>(
    projected: Option<JsonRef<'v>>,
    location: &str,
    name: &str,
) -> Option<JsonRef<'v>> {
    let slots = projected?.get(location)?.members()?;
    slots
        .filter(|slot| {
            slot.name.as_str().is_some_and(|written| {
                written == name || (location == "header" && written.eq_ignore_ascii_case(name))
            })
        })
        .map(|slot| slot.value)
        .next()
}

/// What pull would write, keeping the binding's response adaptation and `x-` members, and
/// its `media` in place of pull's when `media` is the author's. `encoded` says whether
/// `querystringEncoded` still applies.
fn with_authored(
    data: JsonRef<'_>,
    written: JsonRef<'_>,
    media: bool,
    response_media: bool,
    encoded: bool,
    parts: &PartMedia<'_>,
    query_parts: &PartMedia<'_>,
) -> Result<JsonValue, Error> {
    let choices = [("partMedia", parts), (QUERY_PART_MEDIA, query_parts)];
    let authored = data.members().into_iter().flatten().filter(|member| {
        member.name.as_str().is_some_and(|name| {
            name.starts_with("x-")
                || matches!(&*name, "output" | "failure" | "responseRecords")
                || encoded && name == QUERY_ENCODED
                || response_media && name == "responseMedia"
                || choices
                    .iter()
                    .any(|(place, parts)| name == *place && parts.is_empty())
                    && member.value.members().is_some_and(|m| m.len() == 0)
        })
    });
    let own_media = data
        .members()
        .into_iter()
        .flatten()
        .find(|member| media && member.name.as_str().as_deref() == Some("media"));
    let mut members = Vec::new();
    for member in written.members().into_iter().flatten() {
        match member.name.as_str().as_deref() {
            Some("media") if media => {}
            Some("responseMedia") if response_media => {}
            Some("partMedia" | QUERY_PART_MEDIA) => {}
            Some("method" | "additionalMethod") => {
                members.push(member);
                members.extend(own_media);
            }
            _ => members.push(member),
        }
    }
    members.extend(authored);
    let mut out = String::from("{");
    for (index, member) in members.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        J::str(&member.name.as_str().unwrap_or_default()).write(&mut out);
        out.push(':');
        out.push_str(&member.value.text());
    }
    for (place, parts) in choices {
        if !parts.is_empty() {
            out.push_str(&format!(",\"{place}\":"));
            part_media_data(parts).write(&mut out);
        }
    }
    out.push('}');
    JsonValue::parse_with_limits(out, crate::admitted_json_limits()).map_err(limit)
}

type PartMedia<'a> = BTreeMap<Cow<'a, str>, MediaChoice<'a>>;

/// Pull's choices for a whole-query form, with the matching authored ones in their place.
fn query_part_media_for_pull<'a>(
    data: &BindingData<'a>,
    projection: &'a Projection,
    profile: &analysis::Profile,
) -> PartMedia<'a> {
    let Some(query) = &profile.whole_query else {
        return PartMedia::new();
    };
    part_entries(projection.data.get(QUERY_PART_MEDIA))
        .chain(
            part_entries(data.query_part_media).filter(|(name, choice)| {
                crate::form::check_part_media(query.view(), false, name, choice).is_ok()
            }),
        )
        .collect()
}

/// For the request media the binding would send, keep matching authored choices and use
/// pull's choices for the remaining parts of the projected Media Type Object.
fn part_media_for_pull<'a>(
    data: &BindingData<'a>,
    projection: &'a Projection,
    profile: &analysis::Profile,
    media: Option<&str>,
) -> PartMedia<'a> {
    let body = profile.body.as_ref();
    let projected = projection
        .data
        .get("media")
        .and_then(|media| media.as_str());
    let same_body = body.is_some_and(|b| {
        media == projected.as_deref()
            || media.is_some_and(|m| b.applies_chosen(m, projected.as_deref()))
    });
    let mut parts = BTreeMap::new();
    parts.extend(part_entries(projection.data.get("partMedia")).filter(|_| same_body));
    parts.extend(
        part_entries(data.part_media)
            .filter(|(name, choice)| profile.matches_part_media(media, name, choice)),
    );
    parts
}

fn part_media_data(parts: &PartMedia<'_>) -> J {
    J::Obj(
        parts
            .iter()
            .map(|(name, media)| (name.to_string(), J::from(*media)))
            .collect(),
    )
}

fn changes_part_projection(
    projection: &Projection,
    profile: &analysis::Profile,
    media: Option<&str>,
    parts: &PartMedia<'_>,
) -> bool {
    if parts.is_empty()
        || &part_entries(projection.data.get("partMedia")).collect::<PartMedia<'_>>() == parts
    {
        return false;
    }
    let Some(body) = &profile.body else {
        return false;
    };
    let Ok(authored) =
        JsonValue::parse_with_limits(part_media_data(parts).text(), crate::admitted_json_limits())
    else {
        return true;
    };
    let original = body.projected_with_parts(media, None);
    let adapted = body.projected_with_parts(media, Some(authored.view()));
    match (original, adapted) {
        (Some(original), Some(adapted)) => original.members != adapted.members,
        _ => true,
    }
}

/// The original slot for each unoccupied destination with exactly one source.
type MovedSlots<'a> = BTreeMap<(&'static str, String), JsonRef<'a>>;

fn slot_name(location: &str, name: &str) -> String {
    if location == "header" {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

fn moved_slots<'a>(map: JsonRef<'a>, profile: &analysis::Profile) -> MovedSlots<'a> {
    let mut candidates = BTreeMap::new();
    for from in LOCATIONS {
        for slot in map
            .get(from)
            .and_then(|m| m.members())
            .into_iter()
            .flatten()
        {
            let Some(name) = slot.name.as_str() else {
                continue;
            };
            if profile.declares(from, &name) {
                continue;
            }
            let mut destinations = LOCATIONS
                .into_iter()
                .filter(|to| profile.declares(to, &name));
            let Some(to) = destinations.next() else {
                continue;
            };
            if destinations.next().is_some() || projected_slot(Some(map), to, &name).is_some() {
                continue;
            }
            candidates
                .entry((to, slot_name(to, &name)))
                .and_modify(|value| *value = None)
                .or_insert(Some(slot.value));
        }
    }
    candidates
        .into_iter()
        .filter_map(|(key, slot)| Some((key, slot?)))
        .collect()
}

/// The binding data an author's input side needs now that the wire requires it, or `None`
/// when it needs nothing: slots naming parameters the target no longer declares, and a
/// `body` slot without a request body, are removed; each required parameter without a slot,
/// and a required body, gets the slot pull would write; `media` is set or removed where
/// the declarations now need or reject it, and removed with the request body. A map that is
/// pull's but for renamed path slots also gets the optional ones, as any map of pull's does,
/// but for those whose member name is in `taken`.
fn wire(
    raw: JsonRef<'_>,
    data: &BindingData<'_>,
    profile: &analysis::Profile,
    projection: &Projection,
    keep_response: bool,
    moves: &MovedSlots<'_>,
    taken: &BTreeSet<String>,
) -> Option<J> {
    let mut changed = false;
    let mut members: Vec<(String, J)> = Vec::new();
    let mut map_written = None;
    let mut adds_body = false;
    if let Some(map) = data.input {
        let renamed = generated_but(map, projection, profile, true);
        let adds = |member: JsonRef<'_>| {
            renamed && member.as_str().is_none_or(|name| !taken.contains(&*name))
        };
        let mut locations: Vec<(String, J)> = Vec::new();
        for member in map.members().into_iter().flatten() {
            let location = member.name.as_str().unwrap_or_default().into_owned();
            if location == "body" {
                if profile.body.is_none() {
                    changed = true;
                } else {
                    locations.push((location, J::Raw(member.value.text().into_owned())));
                }
                continue;
            }
            let of_body = location == FILE_NAMES || location == PART_HEADERS;
            if of_body || location == FORM_DATA && rest_form(member.value) {
                if of_body || profile.form.is_some() {
                    locations.push((location, J::Raw(member.value.text().into_owned())));
                } else {
                    changed = true;
                }
                continue;
            }
            let mut slots = Vec::new();
            let mut removed = false;
            for slot in member.value.members().into_iter().flatten() {
                let name = slot.name.as_str().unwrap_or_default();
                if profile.declares(&location, &name) {
                    slots.push((name.into_owned(), J::Raw(slot.value.text().into_owned())));
                } else {
                    changed = true;
                    removed = true;
                }
            }
            // A location emptied by a move or removal would itself be
            // dropped by the next pull. Preserve explicit empty locations.
            if !removed || !slots.is_empty() {
                locations.push((location, J::Obj(slots)));
            }
        }
        // Each required parameter's slot as pull writes it, from the projected member map.
        let projected = projection.data.get("input");
        for location in LOCATIONS {
            let written = projected.and_then(|m| m.get(location));
            for slot in written.and_then(|w| w.members()).into_iter().flatten() {
                let Some(name) = slot.name.as_str() else {
                    continue;
                };
                let moved = moves.get(&(location, slot_name(location, &name)));
                if moved.is_none() && !requires(profile, location, &name) && !adds(slot.value) {
                    continue;
                }
                if projected_slot(Some(map), location, &name).is_some() {
                    continue;
                }
                changed = true;
                let value = J::Raw(moved.copied().unwrap_or(slot.value).text().into_owned());
                match locations.iter_mut().find(|(l, _)| l == location) {
                    Some((_, J::Obj(slots))) => slots.push((name.into_owned(), value)),
                    _ => locations.push((
                        location.to_owned(),
                        J::Obj(vec![(name.into_owned(), value)]),
                    )),
                }
            }
        }
        let body = projected.and_then(|m| m.get("body"));
        adds_body = map.get("body").is_none() && (profile.body_required || body.is_some_and(adds));
        if adds_body {
            changed = true;
            locations.push(("body".into(), J::Str(PAYLOAD_MEMBER.into())));
        }
        map_written = Some(J::Obj(locations));
    }
    // Content may be sent when the target declares a body or form and the binding can supply
    // one.
    let content = if profile.form.is_some() {
        match &map_written {
            Some(J::Obj(locations)) => locations.iter().any(|(at, _)| at == FORM_DATA),
            _ => true,
        }
    } else {
        profile.body.is_some()
            && data
                .input
                .is_none_or(|map| map.get("body").is_some() || adds_body)
    };
    let projected_media = projection.data.get("media").and_then(|m| m.as_str());
    // A `media` no declared key matches makes the binding unusable, so it goes, with the
    // request body or alone; where content can still be sent, pull's own choice replaces it.
    let media = match (data.media.as_deref(), &profile.body) {
        (media, None) if profile.form.is_some() => media,
        (Some(_), None) => {
            changed = true;
            None
        }
        (Some(media), Some(body)) if !body.matches(media) => {
            changed = true;
            projected_media.as_deref().filter(|_| content)
        }
        (None, Some(_)) if content && projected_media.is_some() => {
            changed = true;
            projected_media.as_deref()
        }
        (media, _) => media,
    };
    // The names of files go with the form that carries them.
    let unnamed = match (
        &profile.form,
        data.input.and_then(|map| map.get(FILE_NAMES)),
    ) {
        (Some(form), Some(names)) => (names.members().into_iter().flatten()).any(|slot| {
            (slot.name.as_str()).is_some_and(|name| form.misplaced_name(&name, media).is_some())
        }),
        _ => crate::binding::file_name_media(profile, media).is_err(),
    };
    // So do the headers of parts with a body that has parts.
    let headless = crate::binding::part_headers_media(profile, media).is_err();
    if let Some(J::Obj(locations)) = &mut map_written
        && (unnamed || headless)
    {
        let kept = locations.len();
        locations.retain(|(location, _)| {
            !(unnamed && location == FILE_NAMES || headless && location == PART_HEADERS)
        });
        changed |= locations.len() != kept;
    }
    let formats =
        crate::formats::proposed(profile, media, Some(data), |_, _| true, &mut Vec::new());
    let formatted = formats.as_ref().and_then(|value| {
        JsonValue::parse_with_limits(value.text(), crate::admitted_json_limits()).ok()
    });
    changed |= match (raw.get("arrayFormat"), formatted.as_ref()) {
        (Some(old), Some(new)) => old.to_owned().semantic_eq(new) != Some(true),
        (None, None) => false,
        _ => true,
    };
    if let Some(formats) = formats {
        members.push(("arrayFormat".into(), formats));
    }
    if content {
        let parts = part_media_for_pull(data, projection, profile, media);
        changed |= part_entries(data.part_media).collect::<PartMedia<'_>>() != parts;
        if !parts.is_empty() {
            members.push(("partMedia".into(), part_media_data(&parts)));
        }
    }
    let query_encoded = data.query_encoded && profile.whole_query_given_as_text();
    changed |= data.query_encoded != query_encoded;
    let query_parts = query_part_media_for_pull(data, projection, profile);
    changed |= part_entries(data.query_part_media).collect::<PartMedia<'_>>() != query_parts
        || data.query_part_media.is_some() && profile.whole_query.is_none();
    if !query_parts.is_empty() {
        members.push((QUERY_PART_MEDIA.into(), part_media_data(&query_parts)));
    }
    if !keep_response {
        let selected = projection.data.get("responseMedia");
        changed |= data.response_media.is_some() || selected.is_some();
        if let Some(selected) = selected {
            members.push(("responseMedia".into(), J::Raw(selected.text().into_owned())));
        }
    }
    if !changed {
        return None;
    }
    for member in raw.members().into_iter().flatten() {
        let Some(name) = member.name.as_str() else {
            continue;
        };
        match &*name {
            "media" => {}
            "arrayFormat" => {}
            "partMedia" if content => {}
            QUERY_PART_MEDIA => {}
            QUERY_ENCODED if !query_encoded => {}
            "responseMedia" if !keep_response => {}
            "input" => {
                if let Some(map) = &map_written {
                    members.push(("input".into(), map.clone()));
                }
            }
            "path" | "method" | "additionalMethod" => {
                members.push((name.to_string(), J::Raw(member.value.text().into_owned())));
                if name != "path"
                    && let Some(media) = media
                {
                    members.push(("media".into(), J::Str(media.to_owned())));
                }
            }
            _ => members.push((name.to_string(), J::Raw(member.value.text().into_owned()))),
        }
    }
    Some(J::Obj(members))
}

/// Check a proposed repair under the same binding and target rules as invocation.
fn checked_repair(data: &str, profile: &analysis::Profile) -> Result<JsonValue, (Message, Remedy)> {
    let limits = crate::admitted_json_limits();
    let value = JsonValue::parse_with_limits(data, limits).map_err(|error| {
        let setting = match error.code() {
            "byte-limit" => "JsonLimits.max_bytes",
            "depth-limit" => "JsonLimits.max_depth",
            "node-limit" => "JsonLimits.max_nodes",
            _ => {
                return (
                    "The proposed binding data could not be read as JSON.".into(),
                    Remedy::binding_data(""),
                );
            }
        };
        let (maximum, unit) = match setting {
            "JsonLimits.max_bytes" => (limits.max_bytes, " bytes of JSON"),
            "JsonLimits.max_depth" => (limits.max_depth, " nested JSON containers"),
            _ => (limits.max_nodes, " JSON tokens"),
        };
        (
            message!(
                "Reading the proposed binding data reached {} (maximum {}{}).",
                Message::from(setting),
                maximum,
                Message::from(unit)
            ),
            Remedy::implementation("admission of larger binding data"),
        )
    })?;
    let data = match BindingData::read(value.view()) {
        Ok(data) => data,
        Err(unacted) => {
            let crate::stop::Stop::Refused(refusal) = crate::invocation::unacted_refusal(unacted)
            else {
                unreachable!("binding admission yields a refusal");
            };
            return Err((
                Message::default().value(refusal.sentence()),
                refusal.remedy().clone().stated(),
            ));
        }
    };
    if let Some((_, _, cause, remedy)) = data.unusable_because(profile) {
        return Err((cause, remedy));
    }
    Ok(value)
}

/// Whether the target requires a parameter of this name in `location`, a header's name
/// compared ignoring ASCII case.
fn requires(profile: &analysis::Profile, location: &str, name: &str) -> bool {
    let compared = if location == "header" {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    };
    profile
        .parameters
        .get(location)
        .and_then(|declared| declared.get(&compared))
        .copied()
        == Some(true)
}

/// The entry of a valid binding with an expression, which its author reviews.
fn expression_unjudged(
    binding: &openbindings::Binding,
    expressions: &crate::binding::Expressions<'_>,
) -> Option<Row> {
    let (first, _) = expressions.each().next()?;
    let code = match first {
        "/input" => "input-not-mapped",
        _ => "output-adapted",
    };
    let at = crate::request::pointer_token(binding.key());
    let remedy = Remedy::obi_document(format!("/bindings/{at}")).stated();
    Some(unassessed(code, EXPRESSION, &remedy))
}

/// Resource evidence uses the inventory limitation's shape on every report row.
fn resource_details(needs: &crate::needs::Needs) -> Row {
    let mut details = Row::new();
    if !needs.resources.is_empty() {
        details.insert("inventory", inventory(&needs.resources));
    }
    details
}

fn inventory(resources: &BTreeSet<String>) -> J {
    let resources = J::Arr(resources.iter().map(|uri| J::str(uri)).collect());
    Row::from([("requiredResources", resources)]).into()
}

/// The evidence for what pull leaves out: the resources it needs, or the declaration.
fn needs_details(needs: &crate::needs::Needs) -> Row {
    let mut details = resource_details(needs);
    if needs.omitted_constraint
        && let Some(pointer) = needs.pointer()
    {
        details.insert(
            "declaration",
            J::str(&crate::needs::display_pointer(pointer)),
        );
    }
    details
}

/// Encode notices where an entry lists them.
fn rows(notices: Vec<Row>) -> J {
    J::Arr(notices.into_iter().map(J::from).collect())
}

// Limit the entire search as well as individual comparisons. After the work
// has been spent, unproved candidates stay possible and cannot establish a pair.
const MIN_RENAME_WORK: usize = 16_384;
/// The steps that comparing the slots of renamed operations can take in one pull. Each absent
/// binding is compared with each offered operation, so one comparison's own limits leave the
/// total open. Once it is spent, pull names no candidate and says so ([`RENAMES_UNSOUGHT`]).
/// It counts steps, not time, so every machine gives the same report.
const RENAME_STEPS: usize = 100_000_000;
const RENAMES_UNSOUGHT: &str = " Pull stopped looking for the operation under another path or method, because comparing the operations took too long. It names no possible rename.";

#[cfg(not(test))]
fn rename_steps() -> usize {
    RENAME_STEPS
}
#[cfg(test)]
thread_local! {
    static TEST_RENAME_STEPS: Cell<usize> = const { Cell::new(RENAME_STEPS) };
}
#[cfg(test)]
fn rename_steps() -> usize {
    TEST_RENAME_STEPS.get()
}

/// The caller's cancellation, and a step of what is left at each point that observes it.
struct RenameSteps<'a> {
    control: &'a CancellationToken,
    left: &'a AtomicUsize,
}
impl WorkControl for RenameSteps<'_> {
    fn is_cancelled(&self) -> bool {
        // One thread compares; the trait alone asks for an atomic.
        let left = self.left.load(Relaxed);
        self.left.store(left.saturating_sub(1), Relaxed);
        left == 0 || self.control.is_cancelled()
    }
}

impl renames::Proof for Pull<'_> {
    fn offered(&self, name: &str) -> bool {
        self.relocated.contains_key(name)
    }

    fn source_has_name(&self, name: &str) -> bool {
        self.offered(name)
            || name
                .strip_prefix(self.key_prefix)
                .is_some_and(|base| self.source_names.contains(base))
    }

    fn held(&self, name: &str) -> bool {
        self.has_schema(name) && !self.protected.contains(name)
    }

    fn replaced(&self, name: &str) -> bool {
        self.offered(name)
            && self.has_schema(name)
            && self.schema_verdict(name).0 == Verdict::Different
    }

    fn alias(&self, from: &str, to: &str) -> bool {
        !self
            .disputed
            .iter()
            .any(|(source, held)| source == from && held == to)
    }

    fn direct_only(&self) -> bool {
        self.direct_only
    }

    fn direct_target(&self, from: &str) -> Option<String> {
        self.round.direct.target(from)
    }

    fn direct_names(&self, from: &str, to: &str) -> bool {
        self.round.direct.mentions(from, to)
    }

    fn can_compare(&self, left: usize, right: usize) -> bool {
        left.saturating_mul(right).saturating_mul(MIN_RENAME_WORK) <= self.round.proof_budget.get()
    }

    fn compare_named(&self, from: &str, to: &str) -> Result<Verdict, Error> {
        let pair = (from.to_owned(), to.to_owned());
        if let Some(&verdict) = self.round.named_proofs.borrow().get(&pair) {
            return Ok(verdict);
        }
        let offered = self
            .offered
            .view()
            .get("schemas")
            .and_then(|schemas| schemas.get(from))
            .expect("offered name");
        let held = self
            .original
            .document()
            .view()
            .get("schemas")
            .and_then(|schemas| schemas.get(to))
            .expect("held name");
        let verdict = self.compare_branch(offered, held, &BTreeMap::from([pair.clone()]))?;
        if verdict != Verdict::Unassessed {
            self.round.named_proofs.borrow_mut().insert(pair, verdict);
        }
        Ok(verdict)
    }

    fn compare_branch(
        &self,
        left: JsonRef<'_>,
        right: JsonRef<'_>,
        names: &BTreeMap<String, String>,
    ) -> Result<Verdict, Error> {
        let work = MIN_RENAME_WORK.max(
            left.text()
                .len()
                .saturating_add(right.text().len())
                .saturating_mul(16),
        );
        if work > self.round.proof_budget.get() {
            return Ok(Verdict::Unassessed);
        }
        through::charge(&self.round.proof_budget, work)?;
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(work);
        let targets = names.values().cloned().collect();
        let names = names
            .iter()
            .map(|(from, to)| (from.clone(), crate::stop::quoted(&renames::fragment(to))))
            .collect();
        let scratch = std::cell::Cell::new(work);
        let value = renames::named(left, &names, &scratch, self.control)?
            .unwrap_or_else(|| left.to_owned());
        let held = self.original.schema(right.to_owned());
        self.compare_rewritten(&value, &held, &targets, &limits)
            .map(|(verdict, _)| verdict)
    }
}

/// Why the report is not exhaustive, naming the resources that would establish more and the
/// places in the description pull did not read.
fn limitation(
    prepared: &analysis::Prepared,
    missing: &BTreeSet<String>,
    unread: &crate::unread::Unread,
) -> Row {
    let resources: BTreeSet<_> = prepared
        .document
        .graph_issues()
        .filter_map(|d| {
            d.resource_need()
                .and_then(|r| r.requested_uri())
                .map(str::to_owned)
        })
        .chain(missing.iter().cloned())
        .map(|uri| crate::needs::without_userinfo(&uri))
        .collect();
    let message: Message = if !unread.none() {
        message!(
            "Pull could not read every place where an operation could be. {}",
            unread.sentence()
        )
    } else if prepared.exhaustive {
        "The source references files that were not supplied (OA31-016).".into()
    } else {
        INVENTORY.into()
    };
    let remedy = resources
        .first()
        .map(|uri| Remedy::resource(crate::needs::without_userinfo(uri)))
        .or_else(|| unread.remedy())
        .unwrap_or_else(|| Remedy::description("/paths"));
    let details = Row::from([("inventory", inventory(&resources))]);
    notice("code", "inventory-incomplete", &message, &remedy, details)
}
fn parameter_notice(
    field: &'static str,
    unit: &analysis::Unit,
    parameter: &projection::Dropped,
    constant: bool,
    control: &CancellationToken,
) -> Result<Row, Error> {
    let pointer = described(unit, control)?
        .ok()
        .and_then(|description| {
            description
                .parameters
                .iter()
                .find(|p| {
                    p.name() == parameter.name
                        && p.location() != dynamic_openapi_client::ParameterLocation::QueryString
                        && projection::place(p.location()) == parameter.location
                })
                .map(|p| {
                    let pointer = p.resolved().target.location().pointer;
                    if p.location() == dynamic_openapi_client::ParameterLocation::Header
                        && !analysis::token(p.name())
                    {
                        format!("{pointer}/name")
                    } else {
                        pointer
                    }
                })
        })
        .unwrap_or_else(|| format!("{}/parameters", unit.source_ref));
    let mut details = Row::from([
        ("in", J::str(parameter.location)),
        ("name", J::str(&parameter.name)),
    ]);
    if let Some(rule) = parameter.rule {
        details.insert("rule", J::str(rule));
    }
    // The kind leaves these out whatever the description says, so nothing in it is wrong.
    let ruled = matches!(
        parameter.rule,
        Some("OA20-031" | "OA31-063" | "OA31-074" | "OA31-104" | "OA31-108" | "OA31-109")
    );
    let code = if constant {
        projection::CONSTANT_LOSS
    } else {
        projection::PARAMETER_LOSS
    };
    Ok(notice(
        field,
        code,
        &parameter.sentence(constant),
        &(!ruled).then(|| Remedy::description(pointer)),
        details,
    ))
}

/// The context that can hold the cookie, which `context` already says.
fn cookie_remedy(context: &str) -> Option<Remedy> {
    (context == projection::COOKIE_API_KEY).then(|| Remedy::context("/credentials").stated())
}

/// What a report says of one thing: a code, a sentence with the next step, and details.
/// Added entries and omissions name their code `reasonCode`, an existing entry's notices
/// `code`.
fn notice<'r>(
    field: &'static str,
    code: &str,
    message: &str,
    remedy: impl Into<Option<&'r Remedy>>,
    mut details: Row,
) -> Row {
    let mut row = Row::from([(field, J::str(&crate::qualified(code)))]);
    let message = match remedy.into() {
        Some(remedy) => {
            details.insert("remedy", remedy.into());
            String::from(remedy.render(Message::default().value(message)))
        }
        None => message.to_owned(),
    };
    row.insert("message", J::Str(message));
    if !details.is_empty() {
        row.insert("details", details.into());
    }
    row
}

/// A convention is not a binding author's election. Never write it into binding
/// data or confuse it with the choice of a success response representation.
fn wildcard_request_notice(
    field: &'static str,
    unit: &analysis::Unit,
    data: JsonRef<'_>,
) -> Option<Row> {
    use dynamic_openapi_client::inspect::Method;
    let method = unit.operation.method();
    let profile = unit.pull_profile().ok()?;
    if !matches!(method, Method::Post | Method::Put)
        && (profile.kind != crate::Kind::Swagger20 || method == Method::Patch)
        || data.get("media").is_some()
        || data
            .get("input")
            .is_some_and(|map| map.kind() == JsonKind::Object && map.get("body").is_none())
    {
        return None;
    }
    let body = profile.body.as_ref()?;
    let (range, _) = body.wildcard_json()?;
    let mut details = Row::from([("media", J::str("application/json"))]);
    let declared = if body.unrestricted() {
        "without consumes".to_owned()
    } else {
        details.insert("range", J::str(range));
        format!("under the declared range {range:?}")
    };
    Some(notice(
        field,
        "wildcard-request-json",
        &format!(
            "The kind uses application/json for a supplied request body {declared} when the binding omits media."
        ),
        None,
        details,
    ))
}

fn input_notice(note: &projection::InputNote, data: JsonRef<'_>, field: &'static str) -> Row {
    let pointer = input_pointer(note, data);
    let mut details = Row::new();
    if let Some(pointer) = pointer {
        details.insert("inputPointer", J::Str(pointer));
    }
    notice(field, note.code, &note.message, None, details)
}

fn input_pointer(note: &projection::InputNote, data: JsonRef<'_>) -> Option<String> {
    use crate::request::pointer_token;
    let body = note.location == "body";
    let mut pointer = if let Some(map) = data.get("input") {
        let slots = map.get(note.location)?;
        let slot = if body { slots } else { slots.get(&note.name)? };
        match Slot::read(slot, body)? {
            Slot::Member(member) => format!("/{}", pointer_token(&member)),
            Slot::Const(_) => return None,
            Slot::Rest => {
                // A residual body cannot take a member already mapped to a parameter.
                if LOCATIONS
                    .iter()
                    .filter_map(|loc| map.get(loc))
                    .flat_map(|slots| slots.members().into_iter().flatten())
                    .any(|slot| slot.value.as_str().as_deref() == Some(note.name.as_str()))
                {
                    return None;
                }
                String::new()
            }
        }
    } else if body {
        "/body".to_owned()
    } else {
        format!("/{}/{}", note.location, pointer_token(&note.name))
    };
    if body {
        pointer.push('/');
        pointer.push_str(&pointer_token(&note.name));
    }
    if let Some(name) = &note.nested {
        pointer.push('/');
        pointer.push_str(&pointer_token(name));
    }
    Some(pointer)
}

fn judged_parts_current(message: &str, remedy: &Remedy) -> Row {
    let mut entry = unassessed(ONLY_UNJUDGED_MEMBERS, message, remedy);
    entry.insert("judgedPartsCurrent", J::Bool(true));
    entry
}
fn unassessed(reason: &str, message: &str, remedy: &Remedy) -> Row {
    labelled("unassessed", reason, message, remedy, Row::new())
}
fn labelled(status: &str, reason: &str, message: &str, remedy: &Remedy, details: Row) -> Row {
    let mut row = notice("reasonCode", reason, message, remedy, details);
    row.insert("status", J::str(status));
    row
}

fn limit<E>(_: E) -> Error {
    Error::over_results("result-limit")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// A conformant document with one source embedding `description` and the given
    /// operations and bindings.
    fn document(
        description: &serde_json_compat::Value,
        operations: serde_json_compat::Value,
        bindings: serde_json_compat::Value,
    ) -> ConformantDocument {
        let source = serde_json_compat::json!({"document": description.to_string()});
        let document = serde_json_compat::json!({
            "openbindings": "0.2.0",
            "operations": operations,
            "sources": {"api": {"kind": crate::KIND_31, "data": source}},
            "bindings": bindings
        });
        openbindings::Document::parse(document.to_string())
            .unwrap()
            .validate()
            .unwrap()
            .conformant()
            .unwrap()
    }

    #[test]
    fn text_parameter_advice_keeps_other_declarations_and_resources_first() {
        use crate::needs::Needs;
        use serde_json_compat::{Value, json};
        let row = |needs: &Needs| {
            let notice = schema_loss_notice("reasonCode", needs);
            serde_json_compat::from_str::<Value>(&J::from(notice).text()).unwrap()
        };
        let mut text = Needs::default();
        text.text_parameter("/parameter");
        text.text_parameter("/second");
        let only = row(&text);
        assert_eq!(
            only["details"],
            json!({"remedy":{"kind":"description","target":"/parameter"}})
        );
        let shown = only["message"].as_str().unwrap();
        assert_eq!(shown.matches("Check the service's text format.").count(), 1);
        assert!(shown.contains("/parameter") && shown.contains("/second"));
        assert!(!shown.contains("Correct the description"));
        for first in [false, true] {
            let combine = |other: Needs| {
                let mut all = Needs::default();
                let pair = if first {
                    [&text, &other]
                } else {
                    [&other, &text]
                };
                for part in pair {
                    all.extend(part);
                }
                row(&all)
            };
            let mut bad = Needs::default();
            bad.unread("/broken");
            let notice = combine(bad.clone());
            assert_eq!(
                notice["details"],
                json!({"remedy":{"kind":"description","target":"/broken"}})
            );
            let shown = notice["message"].as_str().unwrap();
            assert!(shown.ends_with(r#"Correct the description at "/broken"."#));
            assert!(!shown.contains("Check the service's text format."));
            let mut omitted = Needs::default();
            omitted.omitted("/not-projected");
            assert_eq!(
                combine(omitted)["details"],
                json!({"declaration":"/not-projected"})
            );
            let uri = "https://schema.example.test/x.json";
            bad.resources.insert(uri.to_owned());
            let notice = combine(bad);
            assert_eq!(
                notice["reasonCode"],
                "openbindings.openapi.referenced-resource-missing"
            );
            assert_eq!(
                notice["details"],
                json!({"inventory":{"requiredResources":[uri]},"remedy":{"kind":"resource","target":uri}})
            );
            assert!(
                notice["message"]
                    .as_str()
                    .unwrap()
                    .ends_with("Supply the resource at https://schema.example.test/x.json.")
            );
        }
    }

    #[test]
    fn shortened_text_advice_shows_the_selected_declaration_once_and_masks_it() {
        use crate::needs::Needs;
        use serde_json_compat::{Value, json};
        for (raw, visible) in [
            ("/paths/~1view/get", "/paths/~1view/get"),
            (
                "/components/https:~1~1user:private@example.test~1ref?key=hidden",
                "/components/https:~1~1example.test~1ref?key=<masked>",
            ),
        ] {
            for (order, shown) in [
                ([2, 10, 11], [2, 10]),
                ([10, 2, 11], [10, 11]),
                ([11, 2, 10], [10, 11]),
            ] {
                let pointer = |base: &str, i: usize| {
                    format!("{base}/parameters/{i}/content/text~1plain/schema")
                };
                let mut all = Needs::default();
                for i in order {
                    let mut part = Needs::default();
                    part.text_parameter(&pointer(raw, i));
                    all.extend(&part);
                    all.extend(&part);
                }
                let target = pointer(visible, order[0]);
                let entry = schema_loss_notice("reasonCode", &all);
                let notice: Value = serde_json_compat::from_str(&J::from(entry).text()).unwrap();
                assert_eq!(
                    notice["details"],
                    json!({"remedy":{"kind":"description","target":target}})
                );
                let message = notice["message"].as_str().unwrap();
                assert_eq!(message.matches(target.as_str()).count(), 1);
                let found: Vec<_> = message.match_indices(visible).map(|(pos, _)| pos).collect();
                assert_eq!(found.len(), 2);
                for (i, pos) in shown.into_iter().zip(found) {
                    assert!(message[pos..].starts_with(&pointer(visible, i)));
                }
                assert_eq!(message.matches("There is one more.").count(), 1);
                assert_eq!(
                    message.matches("Check the service's text format.").count(),
                    1
                );
                assert!(!message.contains("Correct the description"));
                let rendered = notice.to_string();
                for secret in ["user:", "private", "hidden"] {
                    assert!(!rendered.contains(secret));
                }
            }
        }
    }

    #[test]
    fn rename_comparisons_stop_at_one_total() {
        let control = CancellationToken::new();
        let left = AtomicUsize::new(100);
        let steps = RenameSteps {
            control: &control,
            left: &left,
        };
        let schema = ComparisonContext::new(JsonValue::parse(r#"{"type":"string"}"#).unwrap());
        let schema = schema.schema(JsonValue::parse(r#"{"type":"string"}"#).unwrap());
        let mut found = 0;
        while identical_with_control(Some(&schema), Some(&schema), &Default::default(), &steps)
            .unwrap_or(false)
        {
            found += 1;
            assert!(found < 100, "each comparison takes a step");
        }
        assert!(found > 0 && left.into_inner() == 0);
        assert!(!control.is_cancelled());
    }

    /// What a report says of a target is read from the client's description, which can be long.
    #[test]
    fn a_cancelled_call_ends_inside_the_description_of_a_target() {
        let source = JsonValue::parse(
            r#"{"document":{"openapi":"3.1.2","info":{"title":"T","version":"1"},"servers":[{"url":"https://a.test"}],"paths":{"/a":{"get":{"responses":{"204":{"description":"empty"}}}}}}}"#,
        )
        .unwrap();
        let prepared = analysis::prepare(
            crate::Kind::OpenApi31,
            &source,
            &crate::Options::default(),
            &openbindings::NeverCancelled,
            &crate::Cancellation::default(),
        )
        .unwrap();
        let unit = &prepared.units[0];
        let control = CancellationToken::new();
        let code = "operation-description-unavailable";
        assert!(described(unit, &control).unwrap().is_ok());
        assert!(profile_remedy(unit, code, &control).is_ok());
        control.cancel();
        assert!(described(unit, &control).is_err());
        assert!(profile_remedy(unit, code, &control).is_err());
    }

    /// A search cut off after one of two equal operations must not present it as the only one.
    #[test]
    fn a_search_for_renames_that_was_cut_off_names_none_and_says_so() {
        let operation = serde_json_compat::json!({
            "parameters": [{"name": "limit", "in": "query", "schema": {"type": "integer"}}],
            "responses": {"200": {"description": "ok",
                "content": {"application/json": {"schema": {"type": "string"}}}}}
        });
        let description = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Moved", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/a": {"get": operation}, "/b": {"get": operation}}
        });
        let operations = serde_json_compat::json!({"old": {
            "input": {"type": "object", "properties": {"limit": {"type": "integer"}},
                "additionalProperties": false},
            "output": {"type": "string"}
        }});
        let bindings = serde_json_compat::json!({"old.api": {"operation": "old", "source": "api",
            "data": {"path": "/old", "method": "get", "input": {"query": {"limit": "limit"}}}}});
        let pull = |steps| {
            TEST_RENAME_STEPS.set(steps);
            let request = PullRequest::new(
                document(&description, operations.clone(), bindings.clone()),
                "api",
            );
            let result = OpenApi::default().pull(&request, &CancellationToken::new());
            TEST_RENAME_STEPS.set(RENAME_STEPS);
            let report = result.unwrap().value().value().text().into_owned();
            let report: serde_json_compat::Value = serde_json_compat::from_str(&report).unwrap();
            let entry = report["report"]["existing"][0].clone();
            let named = entry["details"]["renameCandidates"]
                .as_array()
                .map_or(0, Vec::len);
            let said = entry["message"]
                .as_str()
                .unwrap()
                .contains(RENAMES_UNSOUGHT);
            (named, said)
        };
        assert_eq!(pull(RENAME_STEPS), (2, false));
        // Every smaller total, from none to one that suffices, gives both names or none.
        let mut steps = 0;
        let mut cut = 0;
        while pull(steps) != (2, false) {
            assert_eq!(pull(steps), (0, true), "{steps}");
            cut += 1;
            steps = (steps * 5 / 4).max(steps + 1);
        }
        assert!(cut > 2, "{cut}");
    }

    /// A Swagger 2.0 `Content-Type` header slot is never pull's, even once the source withdraws
    /// the parameter and the slot reads like one pull would write, while the same map under
    /// OpenAPI 3.1 and another withdrawn Swagger header still read as pull's. Asked again, the
    /// answer is the same.
    #[test]
    fn a_withdrawn_swagger_content_type_slot_stays_the_authors() {
        let swagger = r#"{"document":{"swagger":"2.0","info":{"title":"Notes","version":"1"},"host":"notes.example.test","schemes":["https"],"paths":{"/notes":{"post":{"parameters":[{"name":"note","in":"body","schema":{"type":"object"}}],"consumes":["application/json"],"responses":{"204":{"description":"empty"}}}}}}}"#;
        let openapi = r#"{"document":{"openapi":"3.1.2","info":{"title":"Notes","version":"1"},"servers":[{"url":"https://notes.example.test"}],"paths":{"/notes":{"post":{"requestBody":{"content":{"application/json":{"schema":{"type":"object"}}}},"responses":{"204":{"description":"empty"}}}}}}}"#;
        let options = crate::Options::default();
        let cancellation = crate::Cancellation::default();
        for (kind, label, source, maps) in [
            (
                crate::Kind::Swagger20,
                "2.0",
                swagger,
                [
                    (
                        r#"{"header":{"Content-Type":"Content-Type"},"body":"payload"}"#,
                        false,
                    ),
                    (r#"{"header":{"content-TYPE":"content-TYPE"}}"#, false),
                    (
                        r#"{"header":{"Content-Type":"header_Content-Type"}}"#,
                        false,
                    ),
                    (
                        r#"{"header":{"Content-Type":{"const":"application/json"}}}"#,
                        false,
                    ),
                    (r#"{"header":{"X-Trace":"X-Trace"},"body":"payload"}"#, true),
                ],
            ),
            (
                crate::Kind::OpenApi31,
                "3.1",
                openapi,
                [
                    (
                        r#"{"header":{"Content-Type":"Content-Type"},"body":"payload"}"#,
                        true,
                    ),
                    (r#"{"header":{"content-TYPE":"content-TYPE"}}"#, true),
                    (r#"{"header":{"Content-Type":"header_Content-Type"}}"#, true),
                    (
                        r#"{"header":{"Content-Type":{"const":"application/json"}}}"#,
                        true,
                    ),
                    (r#"{"header":{"X-Trace":"X-Trace"},"body":"payload"}"#, true),
                ],
            ),
        ] {
            let source = JsonValue::parse(source).unwrap();
            let prepared = analysis::prepare(
                kind,
                &source,
                &options,
                &openbindings::NeverCancelled,
                &cancellation,
            )
            .unwrap();
            let unit = &prepared.units[0];
            let profile = unit.pull_profile().unwrap();
            assert!(!profile.declares("header", "Content-Type"), "{label}");
            let mut projector = Projector::new(
                &prepared,
                &openbindings::NeverCancelled,
                &cancellation,
                options.result_bytes,
                &options.limits,
            );
            let projection = projector
                .project(unit, profile, None, None)
                .unwrap()
                .unwrap_or_else(|_| panic!("{label}: the target projects"));
            for (map, generated) in maps {
                let map = JsonValue::parse(map).unwrap();
                for round in 1..=2 {
                    assert_eq!(
                        generated_map(map.view(), &projection, profile),
                        generated,
                        "{label} {} round {round}",
                        map.text()
                    );
                    assert_eq!(
                        generated_but(map.view(), &projection, profile, true),
                        generated,
                        "{label} {} renamed, round {round}",
                        map.text()
                    );
                }
            }
        }
    }

    #[test]
    fn a_proposed_repair_names_the_slot_that_would_refuse() {
        let source = JsonValue::parse(r#"{"document":{"openapi":"3.1.2","info":{"title":"Repairs","version":"1"},"paths":{"/item":{"get":{"responses":{"204":{"description":"Empty"}}}}}}}"#).unwrap();
        let prepared = analysis::prepare(
            crate::Kind::OpenApi31,
            &source,
            &crate::Options::default(),
            &openbindings::NeverCancelled,
            &crate::Cancellation::default(),
        )
        .unwrap();
        let profile = prepared.units[0].pull_profile().unwrap();
        let repair = r#"{"path":"/item","method":"get","input":{"body":"payload"}}"#;
        let (message, remedy) = checked_repair(repair, profile).unwrap_err();
        assert!(message.contains("operation declares no request body"));
        assert_eq!(
            (remedy.kind(), remedy.target()),
            ("bindingData", "/input/body")
        );
    }

    #[test]
    fn an_input_change_is_classified_once_for_bindings_of_one_operation_and_target() {
        // The closed input has twenty properties equal to what pull writes; the source now
        // adds a twenty-first, optional. Forty bindings realize the operation at the target.
        const PROPERTIES: usize = 20;
        const BINDINGS: usize = 40;
        let parameters: Vec<_> = (0..=PROPERTIES)
            .map(|n| serde_json_compat::json!({"name": format!("p{n}"), "in": "query", "schema": {"type": "string"}}))
            .collect();
        let description = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Repeated", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"get": {
                "parameters": parameters,
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let properties: serde_json_compat::Map<_, _> = (0..PROPERTIES)
            .map(|n| {
                (
                    format!("p{n}"),
                    serde_json_compat::json!({"type": "string"}),
                )
            })
            .collect();
        let slots: serde_json_compat::Map<_, _> = (0..PROPERTIES)
            .map(|n| (format!("p{n}"), serde_json_compat::json!(format!("p{n}"))))
            .collect();
        let bindings: serde_json_compat::Map<_, _> = (0..BINDINGS)
            .map(|n| {
                (
                    format!("b{n}"),
                    serde_json_compat::json!({"operation": "op", "source": "api",
                        "data": {"path": "/items", "method": "get", "input": {"query": slots}}}),
                )
            })
            .collect();
        let operations = serde_json_compat::json!({"op": {"input": {
            "type": "object", "properties": properties, "additionalProperties": false
        }}});
        let request = PullRequest::new(
            document(
                &description,
                operations,
                serde_json_compat::Value::Object(bindings),
            ),
            "api",
        );
        let provider = OpenApi::default();
        let result = provider.pull(&request, &CancellationToken::new()).unwrap();
        let report =
            serde_json_compat::from_str::<serde_json_compat::Value>(&result.value().value().text())
                .unwrap();
        let existing = report["report"]["existing"].as_array().unwrap();
        assert_eq!(existing.len(), BINDINGS);
        assert!(
            existing
                .iter()
                .all(|e| e["status"] == "stale" && e["change"] == "dangerous"),
            "{report}"
        );
        // The forty bindings share one identity check and one directional comparison.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn the_report_budget_counts_the_whole_encoded_report() {
        let description = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Empty", "version": "1"},
            "paths": {}
        });
        let request = || {
            PullRequest::new(
                document(
                    &description,
                    serde_json_compat::json!({}),
                    serde_json_compat::json!({}),
                ),
                "api",
            )
        };
        let pull = |result_bytes| {
            let options = crate::Options {
                result_bytes,
                ..Default::default()
            };
            OpenApi::new(options)
                .unwrap()
                .pull(&request(), &CancellationToken::new())
        };
        let result = pull(1 << 20).unwrap();
        let report = JsonValue::parse(&*result.value().value().text())
            .unwrap()
            .get("report")
            .unwrap()
            .text()
            .len();
        // The empty additions fit in two bytes; the empty report, with its keys, arrays and
        // separators, does not.
        let error = pull(2).err().unwrap();
        assert_eq!(
            (error.kind(), error.code()),
            (ErrorKind::Limit, "pull-report-limit")
        );
        assert!(pull(report).is_ok());
        let error = pull(report - 1).err().unwrap();
        assert_eq!(error.code(), "pull-report-limit");
    }

    #[test]
    fn a_repair_is_usable_only_as_a_call_would_admit_it() {
        let description = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Pets", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/pets/{petId}": {
                "post": {
                    "parameters": [{"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "requestBody": {"content": {"application/json": {}}},
                    "responses": {"204": {"description": "empty"}}
                },
                "delete": {
                    "parameters": [{"name": "petId", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "responses": {"204": {"description": "empty"}}
                }
            }}
        });
        let data =
            crate::json(&serde_json_compat::json!({"document": description.to_string()})).unwrap();
        let prepared = analysis::prepare(
            crate::Kind::OpenApi31,
            &data,
            &crate::Options::default(),
            &std::sync::atomic::AtomicBool::new(false),
            &dynamic_openapi_client::Cancellation::default(),
        )
        .unwrap();
        let profile = |method| {
            prepared
                .unit("/pets/{petId}", method)
                .unwrap()
                .1
                .profile
                .as_ref()
                .unwrap()
        };
        for (method, data, admitted) in [
            (
                "post",
                r#"{"path":"/pets/{petId}","method":"post","input":{"path":{"petId":"id"},"body":"payload"}}"#,
                true,
            ),
            (
                "post",
                r#"{"path":"/pets/{petId}","method":"post","media":"application/json"}"#,
                true,
            ),
            (
                "post",
                r#"{"path":"/pets/{petId}","method":"post","input":{"query":{"petId":"id"}}}"#,
                false,
            ),
            // A valid media selection that matches no key is checked only for calls
            // that supply content. This POST also accepts a call without its optional body.
            (
                "post",
                r#"{"path":"/pets/{petId}","method":"post","media":"text/plain"}"#,
                true,
            ),
            (
                "post",
                r#"{"path":"/pets/{petId}","method":"post","input":"$"}"#,
                true,
            ),
            (
                "delete",
                r#"{"path":"/pets/{petId}","method":"delete","input":{"path":{"petId":"id"},"body":"payload"}}"#,
                false,
            ),
            (
                "delete",
                r#"{"path":"/pets/{petId}","method":"delete","media":"application/json"}"#,
                false,
            ),
            (
                "delete",
                r#"{"path":"/pets/{petId}","method":"delete","input":{"path":{"petId":"id"}}}"#,
                true,
            ),
            // A map with no slot for a required parameter could fill no call.
            (
                "delete",
                r#"{"path":"/pets/{petId}","method":"delete","input":{}}"#,
                false,
            ),
        ] {
            assert_eq!(
                checked_repair(data, profile(method)).is_ok(),
                admitted,
                "{data}"
            );
        }
    }

    #[test]
    fn a_shared_constant_is_charged_for_every_binding_that_carries_it() {
        // One required parameter whose schema admits a single 48 KiB string, referenced by
        // two hundred operations: each pulled binding carries the constant, which the
        // result's budget must count before the binding is kept.
        const OPERATIONS: usize = 200;
        let get = serde_json_compat::json!({"get": {
            "parameters": [{"$ref": "#/components/parameters/Tenant"}],
            "responses": {"204": {"description": "empty"}}
        }});
        let paths: serde_json_compat::Map<_, _> = (0..OPERATIONS)
            .map(|n| (format!("/p{n}"), get.clone()))
            .collect();
        let description = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Shared constant", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": paths,
            "components": {"parameters": {"Tenant": {
                "name": "tenant", "in": "query", "required": true,
                "schema": {"type": "string", "const": "t".repeat(48 << 10)}
            }}}
        });
        let request = PullRequest::new(
            document(
                &description,
                serde_json_compat::json!({}),
                serde_json_compat::json!({}),
            ),
            "api",
        );
        let provider = OpenApi::default();
        let error = provider
            .pull(&request, &CancellationToken::new())
            .err()
            .unwrap();
        assert_eq!(
            (error.kind(), error.code()),
            (ErrorKind::Limit, "pull-result-limit")
        );
        // The budget ran out while projecting, not after every binding was built.
        let projected = provider.projections.load(Ordering::Relaxed);
        assert!(projected < OPERATIONS, "{projected} targets projected");
        // A quarter fit, each carrying the constant in its binding and its disclosure.
        let smaller: serde_json_compat::Map<_, _> = (0..OPERATIONS / 4)
            .map(|n| (format!("/p{n}"), get.clone()))
            .collect();
        let mut description = description;
        description["paths"] = serde_json_compat::Value::Object(smaller);
        let request = PullRequest::new(
            document(
                &description,
                serde_json_compat::json!({}),
                serde_json_compat::json!({}),
            ),
            "api",
        );
        let result = OpenApi::default()
            .pull(&request, &CancellationToken::new())
            .unwrap();
        let result =
            serde_json_compat::from_str::<serde_json_compat::Value>(&result.value().value().text())
                .unwrap();
        let bindings = result["additions"]["bindings"].as_object().unwrap();
        assert_eq!(bindings.len(), OPERATIONS / 4);
        assert!(bindings.values().all(|b| {
            b["data"]["input"]["query"]["tenant"]["const"]
                .as_str()
                .map(str::len)
                == Some(48 << 10)
        }));
    }

    #[test]
    fn what_authored_maps_copy_is_charged_for_every_binding_that_copies_it() {
        // One parameter whose schema lists a 48 KiB value, named by the authored member
        // maps of many bindings of one operation, each judged current: every map copies the
        // schema into the input it gives, which the budget for sides counts.
        const BINDINGS: usize = 200;
        let tag = serde_json_compat::json!({"type": "string", "enum": ["t".repeat(48 << 10)]});
        let description = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Tags", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"get": {
                "parameters": [{"name": "tag", "in": "query", "schema": tag}],
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let request = |bindings: usize| {
            let bindings: serde_json_compat::Map<_, _> = (0..bindings)
                .map(|n| {
                    (
                        format!("b{n}"),
                        serde_json_compat::json!({"operation": "op", "source": "api",
                            "data": {"path": "/items", "method": "get", "input": {"query": {"tag": "label"}}}}),
                    )
                })
                .collect();
            let operations = serde_json_compat::json!({"op": {"input": {"type": "object",
                "properties": {"label": tag}, "additionalProperties": false}}});
            PullRequest::new(
                document(
                    &description,
                    operations,
                    serde_json_compat::Value::Object(bindings),
                ),
                "api",
            )
        };
        let error = OpenApi::default()
            .pull(&request(BINDINGS), &CancellationToken::new())
            .err()
            .unwrap();
        assert_eq!(
            (error.kind(), error.code()),
            (ErrorKind::Limit, "pull-result-limit")
        );
        // Half as many fit, each binding current.
        let provider = OpenApi::default();
        let result = provider
            .pull(&request(BINDINGS / 2), &CancellationToken::new())
            .unwrap();
        let report =
            serde_json_compat::from_str::<serde_json_compat::Value>(&result.value().value().text())
                .unwrap();
        let existing = report["report"]["existing"].as_array().unwrap();
        assert_eq!(existing.len(), BINDINGS / 2);
        assert!(existing.iter().all(|e| e["status"] == "current"));
        // Bindings giving the operation the same input are compared once.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn bindings_taking_the_same_part_of_an_input_are_compared_once() {
        use serde_json_compat::{Map, json};
        let text = json!({"type": "string"});
        let parameters: Vec<_> = ["q", "r"]
            .map(|name| json!({"name": name, "in": "query", "schema": text}))
            .into();
        let description = json!({
            "openapi": "3.1.2",
            "info": {"title": "Parts", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/items": {"get": {"parameters": parameters,
                "responses": {"204": {"description": "empty"}}}}}
        });
        let bindings: Map<_, _> = (0..40)
            .map(|n| {
                let member = ["q", "r"][n % 2];
                let binding = json!({"operation": "op", "source": "api", "data": {"path": "/items",
                    "method": "get", "input": {"query": {member: member}}}});
                (format!("b{n}"), binding)
            })
            .collect();
        let operations = json!({"op": {"input": {"type": "object", "additionalProperties": false,
            "properties": {"q": text, "r": text, "note": text}}}});
        let document = document(&description, operations, bindings.into());
        let provider = OpenApi::default();
        let result = (provider.pull(
            &PullRequest::new(document, "api"),
            &CancellationToken::new(),
        ))
        .unwrap();
        let text = result.value().value().text().into_owned();
        assert_eq!(text.matches(r#""status":"current""#).count(), 40, "{text}");
        // One comparison for each part, not for each binding.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 2);
    }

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
                        "data": {"path": "/items", "method": "get", "input": {"query": {"q": "q"}}}}),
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
            serde_json_compat::from_str::<serde_json_compat::Value>(&result.value().value().text())
                .unwrap();
        let existing = report["report"]["existing"].as_array().unwrap();
        assert_eq!(existing.len(), BINDINGS);
        assert!(existing.iter().all(|entry| entry["status"] == "stale"));
        // Every binding realizes the same operation at the same target: one comparison of
        // its input; its output is declared on neither side.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 1);
    }
}
