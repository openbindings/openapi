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
mod generated;
mod renames;
mod targets;
mod through;

use crate::{
    Error, ErrorKind, OpenApi, analysis,
    binding::{BindingData, Slot},
    check,
    projection::{self, J, LOCATIONS, PAYLOAD_MEMBER, Projection, Projector, Relocated},
};
use crate::{Message, Remedy};
use contracts::operation_slot;
use openbindings::{ConformantDocument, JsonKind, JsonRef, JsonValue, WorkControl};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonLimits, Direction, ReferenceContext, SchemaInput,
    Verdict as Compatibility, compare_with_control, identical_with_references_and_control,
};
use openbindings_source_pull::{
    CancellationToken, PullFailure, PullOutcome, PullRequest, PullResult, SourcePuller,
};
use std::{
    borrow::Cow,
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet},
    future::{Ready, ready},
};

const PROFILE_UNSUPPORTED: &str =
    "This implementation cannot faithfully represent the declared operation profile.";
/// The reason a target is excluded when its request body declares only `multipart/*` types
/// other than `multipart/form-data`, which the kinds exclude (OA31-132).
pub(crate) const MEDIA_EXCLUDED: &str = "request-media-excluded";
pub(crate) const FORM_NON_OBJECT: &str = "form-body-non-object";
pub(crate) const NON_OBJECT_MESSAGE: &str =
    "The form body must be an object, but its declared schema admits no object (OA31-073).";
/// The reason a target is not offered when its required request body declares a key that is
/// not a media type, carries `boundary`, holds CR or LF or repeats another, which makes the
/// body unusable (OA31-035).
pub(crate) const MEDIA_UNUSABLE: &str = "request-media-unusable";
/// The reason a target is not offered when its required request body is a form whose
/// member has a property schema of another dialect than OAS's own or JSON Schema 2020-12,
/// which makes the body unusable (OA31-079).
pub(crate) const BODY_DIALECT: &str = "request-body-dialect-unusable";
pub(crate) const FORM_SCHEMA: &str = "form-property-schema-unusable";
pub(crate) const FORM_ENCODING: &str = "form-encoding-declaration-unusable";
pub(crate) const FORM_DECLARATION: &str = "form-schema-declaration-unusable";
pub(crate) const FORM_MISPLACED_DIALECT: &str = "form-schema-dialect-misplaced";
/// The reason a target is not offered when every key of its required request body is text
/// in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-074).
pub(crate) const CHARSET_UNSENDABLE: &str = "request-charset-unsendable";
/// The reasons a target is not offered when its required form body is one a kind rule
/// makes unusable: an Encoding Object's `contentType` (OA31-078), a required multipart
/// Encoding header (OA31-083), or a required member whose part declares a content coding
/// (OA31-084, OA30-019 under the 3.0 kind).
pub(crate) const FORM_CONTENT_TYPE: &str = "form-content-type-unusable";
pub(crate) const FORM_HEADER: &str = "form-header-unusable";
pub(crate) const FORM_PART: &str = "form-part-unsendable";
/// The reason of a form body a kind rule makes unusable, by the rule ([`crate::form::defect`]).
pub(crate) fn form_reason(rule: &str) -> &'static str {
    match rule {
        "OA31-019" => FORM_MISPLACED_DIALECT,
        "OA31-023" => FORM_ENCODING,
        "OA31-078" => FORM_CONTENT_TYPE,
        "OA31-083" => FORM_HEADER,
        _ => FORM_PART,
    }
}
const MEDIA_EXCLUDED_MESSAGE: &str = "The request body is required and declares only multipart media other than multipart/form-data, which the kind excludes.";
/// The reasons a kind rule leaves a target out, by reason, reported `excluded` with the rule
/// (the source-puller interface keeps `implementation-unsupported` for what the kind admits
/// and this implementation did not represent): the exclusions of the kinds' table
/// (OA31-132) a target can meet, each under the rule that applies it, and every other
/// reason a kind rule decides, a "cannot be sent" pin or an unusable declaration. The 3.0
/// kind incorporates each rule but OA30-009, its own. A reason several rules decide names
/// the one that applies to the target ([`analysis::unusable_parameter`]); the rule here is
/// the first of them. With what the report says.
const EXCLUSIONS: &[(&str, &str, &str)] = &[
    (
        "deep-object-shape-unusable",
        "OA31-059",
        "A required deepObject parameter admits no object. Only an object can be sent under this style (OA31-059).",
    ),
    (
        "required-style-value-unsendable",
        "OA31-059",
        "A required value cannot be sent under its declared style (OA31-059).",
    ),
    (
        "querystring-media-excluded",
        "OA32-014",
        "A whole query takes an application/x-www-form-urlencoded form (OA32-014).",
    ),
    (
        analysis::QUERY_BODY_EXCLUDED,
        "OA32-012",
        "QUERY requires content and its media type (OA32-012). Declare a request body with a media type this kind can send.",
    ),
    (MEDIA_EXCLUDED, "OA31-073", MEDIA_EXCLUDED_MESSAGE),
    (
        "additional-method-excluded",
        "OA32-013",
        "CONNECT establishes a tunnel and is excluded by OA32-013.",
    ),
    (
        "request-representation-excluded",
        "OA32-021",
        "The required body has no representation this kind sends.",
    ),
    (FORM_NON_OBJECT, "OA31-073", NON_OBJECT_MESSAGE),
    (
        "security-scheme-excluded",
        "OA31-098",
        "Every security alternative names an http scheme other than basic or bearer, which the kind excludes.",
    ),
    (
        "security-alternative-unusable",
        "OA31-098",
        SECURITY_UNUSABLE,
    ),
    (
        "security-declaration-unusable",
        "OA31-023",
        "The effective security declaration must be an array of Security Requirement Objects (OA31-096, OA31-023).",
    ),
    (
        crate::server::URL_UNUSABLE,
        "OA31-091",
        "The effective server URL cannot be used. Correct the server URL in the description.",
    ),
    (
        "server-scheme-excluded",
        "OA31-093",
        "Every effective server's scheme is neither http nor https, which the kind excludes, and this host accepts no base URL of the caller's own in their place.",
    ),
    (
        "parameter-style-unusable",
        "OA31-059",
        "A required parameter's style and explode form a combination OAS marks n/a, which the kind excludes.",
    ),
    (
        crate::analysis::PARAMETER_REPEATED,
        "OA31-029",
        "A parameters list holds one parameter twice, by name and in, which makes the list unusable and the target with it (OA31-029).",
    ),
    (
        crate::analysis::TRACE_UNSENDABLE,
        "OA31-109",
        "The TRACE request requires content, a credential, a cookie or a header parameter, so it cannot be sent (OA31-109).",
    ),
    (
        "path-key-unusable",
        "OA31-091",
        "The Paths key has unmatched or nested braces. Correct its template expressions in the description (OA31-031, OA31-091).",
    ),
    (
        "path-dot-segment-unusable",
        "OA31-027",
        "The Paths key holds a dot segment or a backslash, which the URL parser would change, so its targets are unusable (OA31-027).",
    ),
    (
        "ambiguous-path-item-merge",
        "OA31-028",
        "A field that changes a request is present in two Path Items of its reference chain, so the Path Item is unusable (OA31-028).",
    ),
    (
        "parameter-name-unusable",
        "OA31-067",
        "A required deepObject parameter's name holds a bracket, its delimiter's written form, so it cannot be sent (OA31-067).",
    ),
    (
        "header-parameter-unusable",
        "OA31-104",
        "A required header parameter names a field the kind owns or a field a header parameter cannot use, or its name is not a token. The target is unusable (OA31-071, OA31-104, OA31-108).",
    ),
    (
        "cookie-parameter-unusable",
        "OA31-072",
        "A required cookie parameter's name is not a token, so it cannot be sent (OA31-072).",
    ),
    (
        "content-parameter-unusable",
        "OA31-063",
        "A required content parameter's media type is a form, or text in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-063, OA31-074).",
    ),
    (
        "response-media-key-unusable",
        "OA31-105",
        "A response media key is not a media range, or carries q, so the target is unusable (OA31-105).",
    ),
    (
        "operation-responses-absent",
        "OA30-009",
        "The operation lacks its required responses field, so its target is unusable (OA30-009).",
    ),
    (
        MEDIA_UNUSABLE,
        "OA31-035",
        "A key of the required request body is not a media type, carries boundary, holds CR or LF, or equals another, which makes the body unusable (OA31-035).",
    ),
    (
        FORM_SCHEMA,
        "OA31-079",
        "A form property schema makes the required request body unusable (OA31-079).",
    ),
    (
        FORM_ENCODING,
        "OA31-023",
        "A defective form encoding makes the required request body unusable (OA31-023).",
    ),
    (
        FORM_DECLARATION,
        "OA31-023",
        "A defective form schema declaration makes the required request body unusable (OA31-023).",
    ),
    (
        FORM_MISPLACED_DIALECT,
        "OA31-019",
        "A misplaced $schema declaration makes the required form body unusable (OA31-019).",
    ),
    (
        BODY_DIALECT,
        "OA31-079",
        "A member of the required request body's form has a property schema of a dialect other than OAS's own or JSON Schema 2020-12, which makes the body unusable (OA31-079).",
    ),
    (
        CHARSET_UNSENDABLE,
        "OA31-074",
        "Every key of the required request body is text in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-074).",
    ),
    (
        analysis::TEMPLATE_UNMATCHED,
        "OA31-031",
        "A template expression of the path corresponds to no path parameter, or a path parameter to no template expression, which makes the target unusable (OA31-031).",
    ),
    (
        "response-declaration-unusable",
        "OA31-023",
        "A response media declaration is malformed, so the target is unusable (OA31-023).",
    ),
    (
        analysis::DECLARATION_UNUSABLE,
        "OA31-023",
        "An effective parameter's declaration is malformed, lacks a field, or holds a reference that does not resolve, which makes the target unusable (OA31-023).",
    ),
    (
        FORM_CONTENT_TYPE,
        "OA31-078",
        "The required form body has a contentType declaration that needs a correction or a multipart media choice (OA31-078).",
    ),
    (
        FORM_HEADER,
        "OA31-083",
        "An Encoding Object of the required multipart body requires a part header other than Content-Type, which nothing supplies, so the body is unusable (OA31-083).",
    ),
    (
        FORM_PART,
        "OA31-084",
        "A required multipart member declares a contentEncoding other than 7bit, 8bit or binary, so its part cannot be sent (OA31-084).",
    ),
];
/// What a report and a refusal say of a target whose every security alternative a kind
/// rule makes unusable, before naming each.
pub(crate) const SECURITY_UNUSABLE: &str =
    "Every security alternative is unusable under OA31-098, so no call can elect one.";
/// The rule and message of a reason a kind rule decides ([`EXCLUSIONS`]), if it is one.
fn exclusion(reason: &str) -> Option<(&'static str, &'static str)> {
    EXCLUSIONS
        .iter()
        .find(|(excluded, ..)| *excluded == reason)
        .map(|(_, rule, message)| (*rule, *message))
}
const CALLER_BASE_URL: &str = " The context member server.baseUrl sets another base URL.";
const KEY_UNRESOLVED: &str = "No generated operation key is unique for this target; the target is not declared invalid or excluded by a kind rule";
const COMPARISON: &str = concat!(
    "The operation's schemas could not be compared with what the source offers. ",
    "Schema comparison allows 128 levels of nesting and reserves up to 64 MiB for intermediate storage."
);
const CONFLICT: &str =
    "The document already identifies an operation by this key, with other schemas.";
const SCHEMA_CONFLICT: &str =
    "The operation needs a schema the document already holds under this key with another shape.";
const STALE: &str = "The binding or its operation differs from what the source now describes.";
/// What a report says of an author's member map naming a slot pull does not project.
const NOT_ASSESSED: &str = "The binding's member map names a slot this implementation does not project, so it does not judge the operation's input.";
const INPUT_NOT_PROJECTED: &str = "The operation's input differs from what this implementation projects, which does not carry every source constraint.";
const OUTPUT_NOT_PROJECTED: &str = "The operation's output differs from what this implementation projects, which does not carry every source constraint.";
const FAILURE: &str = "Pull can compare success responses, but cannot judge whether the operation's output also accepts values from the binding's failure map. Review the mapped failure values and record a keep for this binding.";
const INVENTORY: &str = "The supplied resources and implemented interaction profile do not establish every source unit; no empty/full inventory claim is made";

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
                    .filter(|prefix| openbindings::is_valid_name(prefix))
                    .ok_or_else(|| Error {
                        message: Some("keyPrefix must be an OpenBindings name (OBI-04).".into()),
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
        let source = interface.source(request.source()).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "missing-source",
                crate::Remedy::source_data("/source"),
            )
        })?;
        let prepared = self.prepare(source.kind(), source.data().as_ref(), control)?;
        let (cancellation, relay) = crate::relay(control);
        let mut projector = Projector::new(
            &prepared,
            control,
            &cancellation,
            self.options.result_bytes,
            &self.options.limits,
        )
        .with_key_prefix(key_prefix);
        let mut projections = Vec::with_capacity(prepared.units.len());
        for unit in &prepared.units {
            check(control)?;
            projections.push(match unit.pull_profile() {
                Ok(profile) => {
                    let projection = projector.project(unit, profile, None, None)?;
                    #[cfg(test)]
                    self.projections
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Some(projection)
                }
                Err(_) => None,
            });
        }
        let matches =
            targets::match_bindings(request, key_prefix, &prepared, &projections, control)?;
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
                ["media", "partMedia", "responseMedia", "arrayFormat"]
                    .iter()
                    .any(|name| v.get(name).is_some())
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
            let Ok(mut data) = BindingData::read(raw.view()) else {
                continue;
            };
            let default = projections[*index].as_ref().and_then(|p| p.as_ref().ok());
            let body = renamed
                || projects_authored_body(&mut data, profile, default)
                || data.array_format.map(|a| a.text())
                    != default
                        .and_then(|p| p.data.get("arrayFormat"))
                        .map(|a| a.text());
            let response = data.response_media.as_ref().filter(|choice| {
                let written = default
                    .and_then(|p| p.data.get("responseMedia"))
                    .and_then(|m| m.as_str());
                written != Some(choice.canonical().as_str())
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
                        b.media.map(str::to_owned),
                        b.part_media.map(|p| p.text().to_owned()),
                        b.array_format.map(|p| p.text().to_owned()),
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
            key_prefix,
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
            pull.names = if matches.bound.len() < prepared.units.len() {
                pull.schema_correspondences()?.names()?
            } else {
                BTreeMap::new()
            };
            for index in 0..prepared.units.len() {
                check(control)?;
                if !matches.bound.contains(&index) {
                    let omitted = pull.omitted.len();
                    pull.offer(index, &unmatched)?;
                    if !unmatched.is_empty()
                        && pull.omitted.len() > omitted
                        && matches!(pull.projections[index], Some(Ok(_)))
                        && let Some(key) = prepared.units[index].key.as_deref()
                    {
                        pull.omitted_operations
                            .insert(format!("{key_prefix}{key}"), index);
                    }
                }
            }
            let matched_rows = std::mem::take(&mut pull.existing);
            pull.account_existing(unmatched.clone(), &binding_projections, &renamed_parts)?;
            let mut matched_rows = matched_rows.into_iter();
            let mut unmatched_rows = std::mem::take(&mut pull.existing).into_iter();
            pull.existing = order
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
    let Ok(data) = BindingData::read(raw.view()) else {
        return Ok(None);
    };
    let Some(body) = &profile.body else {
        return Ok(None);
    };
    let Some((_, form)) = body.elect(data.media) else {
        return Ok(None);
    };
    let Some(new) = form.schema.and_then(|s| s.get("properties")) else {
        return Ok(None);
    };
    let input = binding.operation().input().map(|s| s.json());
    let Some(old) = input.as_ref().and_then(|s| {
        let member = match data.input {
            None => "body",
            Some(map) => match Slot::read(map.get("body")?, true)? {
                Slot::Member(name) => name,
                _ => return None,
            },
        };
        s.get("properties")?.get(member)?.get("properties")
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
    let held = old.get(previous).unwrap().to_owned();
    let mut found = None;
    for (name, _) in new.members().into_iter().flatten() {
        if old.get(name).is_some()
            || parts.get(name).is_some()
            || !body.matches_part_media(data.media, name, choice)
        {
            continue;
        }
        let edited = openbindings::Document::from_json(raw.clone())
            .edit(&[
                openbindings::Edit::remove(&["partMedia", previous]),
                openbindings::Edit::set(
                    &["partMedia", name],
                    parts.get(previous).unwrap().to_owned(),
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

/// Whether this binding needs a projection of its selected request representation.
fn projects_authored_body(
    data: &mut BindingData<'_>,
    profile: &analysis::Profile,
    default: Option<&Projection>,
) -> bool {
    let Some(body) = &profile.body else {
        return false;
    };
    let Some(selected) = body.selection(data.media) else {
        return false;
    };
    if data.media.is_some() && body.non_object_form(selected).is_some() {
        return false;
    }
    let different_media = data.media.is_some()
        && default.is_none_or(|p| {
            let written = p.data.get("media").and_then(|m| m.as_str());
            body.selection(written) != Some(selected)
        });
    if !part_entries(data.part_media)
        .all(|(name, choice)| body.matches_part_media(data.media, name, choice))
    {
        // Use this key's defaults so judgment can repair the unmatched part choices.
        data.part_media = None;
    }
    different_media
        || data
            .part_media
            .is_some_and(|parts| body.chooses_range_part(selected, parts))
}

/// A comparison's verdict, with the relocated keys it kept as leaves ([`Pull::compare`]).
type Judged = (Verdict, BTreeSet<String>);
type RenameContexts = std::cell::OnceCell<(ComparisonContext, ComparisonContext)>;
struct RenamedSide {
    value: JsonValue,
    verdict: Verdict,
    leaves: BTreeSet<String>,
    pairs: BTreeSet<renames::Pair>,
}
/// Operation key, output flag, projected schema and unjudged members.
type Classified = (String, bool, String, Vec<String>);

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
    form_choice: Option<(Message, Remedy)>,
    /// The proposed binding data, as JSON text.
    data: Option<String>,
    input: Option<String>,
    output: Option<String>,
    remove_output: bool,
    expected: [Option<JsonValue>; 2],
    change: Option<Change>,
    /// What could not be judged, each part once with its reason and what the report says,
    /// in the order found: the first reason labels an unassessed entry, and a stale entry's
    /// message names every part.
    unjudged: Vec<(&'static str, String, Remedy)>,
}
impl Proposal {
    fn change(&mut self, change: Change) {
        self.change = Some(self.change.map_or(change, |c| c.max(change)));
    }
    fn unassessed(&mut self, reason: &'static str, message: impl Into<String>, remedy: Remedy) {
        let message = message.into();
        if !self.unjudged.iter().any(|(_, said, _)| *said == message) {
            self.unjudged.push((reason, message, remedy));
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
    /// Its projected schema, or one it reaches, leaves part of a source schema out.
    Lossy,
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

/// What judging a side around the members it leaves unjudged finds.
enum Around {
    /// The judged parts agree: every difference is in a member left unjudged.
    Agrees(BTreeSet<String>),
    /// The judged parts differ. The side pull would write, keeping the operation's own
    /// schema at each member left unjudged it declares, as JSON text, with the
    /// relocated keys the parts pull writes refer to.
    Differs(String, BTreeSet<String>),
    /// Nothing can be judged around them: the schemas are not objects whose members can be
    /// told apart, or the comparison could not finish.
    Unjudged(BTreeSet<String>),
    /// The judged parts would need a name correspondence the references cannot establish.
    Ambiguous(BTreeSet<String>, String),
}

/// What a report says of each member a side leaves unjudged, grouped by why.
fn unjudged_notes(
    unjudged: &BTreeMap<String, Why>,
    output: bool,
    form_choice: Option<&(Message, Remedy)>,
) -> Vec<(&'static str, String, Remedy)> {
    let side = if output { "output" } else { "input" };
    let mut notes = Vec::new();
    if let Some((message, remedy)) = form_choice
        && let Some((member, _)) = unjudged
            .iter()
            .find(|(_, why)| matches!(why, Why::NonObjectForm { .. }))
    {
        notes.push((
            FORM_NON_OBJECT,
            format!("Pull leaves the operation's input member {member} unjudged. {message}"),
            remedy.clone(),
        ));
    }
    for why in [Why::Lossy, Why::Media, Why::PartMedia, Why::Unsent] {
        let names: Vec<&str> = unjudged
            .iter()
            .filter(|(_, w)| **w == why)
            .map(|(name, _)| name.as_str())
            .collect();
        let (members, them) = match names.as_slice() {
            [] => continue,
            [one] => (format!("member {one}"), "it"),
            [first @ .., last] => (format!("members {} and {last}", first.join(", ")), "them"),
        };
        let (reason, message) = match why {
            Why::Lossy => (
                "schema-contract-not-projected",
                format!(
                    "This implementation does not carry every source constraint of the operation's {side} {members}, so it leaves {them} unjudged."
                ),
            ),
            Why::Media => (
                "input-map-not-assessed",
                format!(
                    "Pull cannot project a body under the binding's selected media, so it leaves the operation's input {members} unjudged."
                ),
            ),
            Why::PartMedia => (
                "input-map-not-assessed",
                format!(
                    "The binding's partMedia choices change the body projection, so pull leaves the operation's input {members} unjudged."
                ),
            ),
            Why::Unsent => (
                "input-map-not-assessed",
                format!(
                    "This implementation does not project the optional request body, which it cannot send under its declared media, so it leaves the operation's input {members} unjudged."
                ),
            ),
            Why::NonObjectForm { .. } => unreachable!("the form body has its own cause"),
        };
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
                field.name.as_str(),
                Some("type" | "properties" | "required" | "additionalProperties")
            )
        })
    {
        schema.get("properties")
    } else {
        None
    }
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
            .is_some_and(|name| b.get(name).is_none())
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
    /// Newly added operations and their source unit indices for rename comparisons.
    operations: BTreeMap<String, (usize, Json)>,
    /// Omitted targets with an operation key and a projected contract to compare.
    omitted_operations: BTreeMap<String, usize>,
    names: BTreeMap<String, String>,
    bindings: BTreeMap<String, Json>,
    added: Vec<Json>,
    existing: Vec<Json>,
    omitted: Vec<Json>,
    missing_files: BTreeSet<String>,
    /// What remains of the report's own budget, `Options.result_bytes`, beside the
    /// additions' bound. Every report entry is charged as it is written, and a schema an
    /// entry copies is checked against what remains before it is copied, so bindings that
    /// each copy one proposal cannot build more than the budget; the whole encoded report
    /// is held to the budget once it is built.
    report: usize,
    /// What remains of the budget, `Options.result_bytes` again, for the schemas pull
    /// copies into the sides it writes through authored member maps ([`through`]).
    sides: std::cell::Cell<usize>,
    /// How an existing operation's slot compares with a target's offer, by the operation's
    /// key, the target and the slot, so bindings sharing all three are compared once, with
    /// the relocated keys the comparison kept as leaves ([`Pull::compare`]).
    judged: RefCell<BTreeMap<(String, usize, bool), Judged>>,
    /// How an existing operation's slot compares with what a member map gives a target, by
    /// the operation's key, the slot and that schema's text, so bindings sharing all three
    /// are compared once.
    mapped: RefCell<BTreeMap<(String, bool, String), Judged>>,
    /// The directional result for bindings sharing the same old and proposed contract.
    classified: RefCell<BTreeMap<Classified, Change>>,
    /// How each existing `schemas` entry compares with the schema relocated under its key,
    /// with the relocated keys the comparison kept as leaves.
    schema_verdicts: RefCell<BTreeMap<String, Judged>>,
    /// The relocated keys a report entry relies on: each is added, or listed in `existing`
    /// when the document already has an entry under it.
    reached: BTreeSet<String>,
    /// The relocated keys an addition or a proposal needs in the pulled document.
    needed: BTreeSet<String>,
    /// Reference correspondences observed while judging existing entries. An active pair
    /// is one a proposal or its comparison actually relies on under the document's name.
    correspondences: RefCell<renames::Correspondences>,
    active_renames: RefCell<BTreeSet<renames::Pair>>,
    direct_only: bool,
    direct: renames::Correspondences,
    proof_budget: std::cell::Cell<usize>,
    named_proofs: RefCell<BTreeMap<renames::Pair, Verdict>>,
    /// The whole sides we could project through each binding's maps.
    expected: BTreeMap<String, [Option<JsonValue>; 2]>,
    protected: BTreeSet<String>,
    unassessed_readers: BTreeMap<String, BTreeMap<&'static str, Json>>,
    disputed: BTreeSet<renames::Pair>,
    changed_sites: BTreeSet<String>,
    references: OnceCell<openbindings::ReferenceReport>,
    edits_slots: bool,
    /// Schema comparisons made.
    #[cfg(test)]
    compared: std::cell::Cell<usize>,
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
        text.push_str(&format!("{}:{}", self::text(key)?.0, schema.schema));
    }
    text.push_str("}}");
    let unbounded = crate::admitted_json_limits();
    JsonValue::parse_with_limits(text.as_bytes(), unbounded).map_err(|_| {
        Error::new(
            ErrorKind::Limit,
            "pull-result-limit",
            crate::Remedy::implementation_limit("result_bytes"),
        )
    })
}

type SchemaEntry = (String, String, BTreeMap<&'static str, Json>);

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
            operations: BTreeMap::new(),
            omitted_operations: BTreeMap::new(),
            names: BTreeMap::new(),
            bindings: BTreeMap::new(),
            added: Vec::new(),
            existing: Vec::new(),
            omitted: Vec::new(),
            missing_files: BTreeSet::new(),
            options,
            report: options.result_bytes,
            sides: std::cell::Cell::new(options.result_bytes),
            judged: RefCell::default(),
            mapped: RefCell::default(),
            classified: RefCell::default(),
            schema_verdicts: RefCell::default(),
            reached: BTreeSet::new(),
            needed: BTreeSet::new(),
            correspondences: RefCell::default(),
            active_renames: RefCell::default(),
            direct_only: false,
            direct: renames::Correspondences::default(),
            proof_budget: std::cell::Cell::new(options.result_bytes),
            named_proofs: RefCell::default(),
            expected: BTreeMap::new(),
            protected: BTreeSet::new(),
            unassessed_readers: BTreeMap::new(),
            disputed: BTreeSet::new(),
            changed_sites: BTreeSet::new(),
            references: OnceCell::new(),
            edits_slots: false,
            #[cfg(test)]
            compared: Default::default(),
        })
    }

    /// Whether `bytes` more fit the report's budget, checked before they are copied.
    fn room(&self, bytes: usize) -> Result<(), Error> {
        if bytes > self.report {
            return Err(Error::new(
                ErrorKind::Limit,
                "pull-report-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            ));
        }
        Ok(())
    }
    /// Charge one written report entry to the report's budget.
    fn charge(&mut self, entry: &Json) -> Result<(), Error> {
        self.room(entry.0.len())?;
        self.report -= entry.0.len();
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

    /// How an offered slot compares with an existing one under the comparison profile and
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
        )
    }

    fn compare_accounting(
        &self,
        offered: Option<&SchemaInput>,
        existing: Option<&SchemaInput>,
        renamed: &BTreeSet<String>,
        limits: &ComparisonLimits,
    ) -> Judged {
        #[cfg(test)]
        self.compared.set(self.compared.get() + 1);
        let relocated = &self.relocated;
        let leaves = RefCell::new(BTreeSet::new());
        let accounted = |reference: ReferenceContext<'_>| {
            if reference.base().is_some() {
                return false;
            }
            if let Some(key) = reference
                .spelling()
                .strip_prefix("#/schemas/")
                .filter(|key| relocated.contains_key(*key))
            {
                leaves.borrow_mut().insert(key.to_owned());
                return true;
            }
            !renamed.is_empty()
                && renames::key(reference.spelling())
                    .is_some_and(|key| renamed.contains(key.as_ref()))
        };
        let verdict = match identical_with_references_and_control(
            offered,
            existing,
            &accounted,
            limits,
            self.control,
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
        renames::align(offered, held, self, self.control)
    }

    fn observe_refs(&self, alignment: &renames::Alignment<'_>) {
        let mut observed = self.correspondences.borrow_mut();
        for pair in &alignment.pairs {
            observed.insert(pair);
        }
    }

    /// Carry the references' correspondence into a second comparison. An authored
    /// reference that can be accounted for is a leaf in the rewritten offer too, so a
    /// change inside its target belongs in the target's own report entry.
    fn compare_renamed(
        &self,
        offered: &JsonValue,
        held: &SchemaInput,
        alignment: renames::Alignment<'_>,
    ) -> Result<Option<RenamedSide>, Error> {
        let pairs = alignment.retargeted.clone();
        let targets: BTreeSet<_> = pairs.iter().map(|(_, to)| to.clone()).collect();
        let Some(value) = alignment.rewritten(offered.text(), &self.sides)? else {
            return Ok(None);
        };
        let (verdict, leaves) =
            self.compare_rewritten(&value, held, &targets, &ComparisonLimits::default())?;
        Ok(Some(RenamedSide {
            value,
            verdict,
            leaves,
            pairs,
        }))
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
            self.compare_accounting(Some(&input), Some(held), targets, limits);
        // These leaves are accounted for by their pairs, not by the source's key.
        leaves.retain(|key| !targets.contains(key));
        check(self.control)?;
        Ok((verdict, leaves))
    }
    /// How an existing operation's slot compares with target `index`'s offer, once per
    /// operation, target and slot, with the relocated keys the comparison relies on.
    fn judge_slot(
        &self,
        operation: &openbindings::Operation,
        index: usize,
        output: bool,
    ) -> Judged {
        if self.direct_only {
            return (Verdict::Same, BTreeSet::new());
        }
        let pair = (operation.key().to_owned(), index, output);
        if let Some(judged) = self.judged.borrow().get(&pair) {
            return judged.clone();
        }
        let judged = self.compare(
            self.offered_slot(index, output).as_ref(),
            self.existing_slot(operation, output).as_ref(),
        );
        self.judged.borrow_mut().insert(pair, judged.clone());
        judged
    }
    /// How an existing operation's slot compares with `side`, what a member map gives the
    /// target, once per operation, slot and schema, with the relocated keys the comparison
    /// relies on.
    fn judge_mapped(
        &self,
        operation: &openbindings::Operation,
        side: &through::Side<'_>,
        output: bool,
    ) -> Judged {
        if self.direct_only {
            return (Verdict::Same, BTreeSet::new());
        }
        let key = (operation.key().to_owned(), output, side.text.to_string());
        if let Some(judged) = self.mapped.borrow().get(&key) {
            return judged.clone();
        }
        let offered = self.offered_context.schema(side.value.clone());
        let judged = self.compare(
            Some(&offered),
            self.existing_slot(operation, output).as_ref(),
        );
        self.mapped.borrow_mut().insert(key, judged.clone());
        judged
    }
    /// How the document's own `schemas` entry under `key` compares with the schema
    /// relocated under it, with the relocated keys the comparison relies on.
    fn schema_verdict(&self, key: &str) -> Judged {
        if let Some(judged) = self.schema_verdicts.borrow().get(key) {
            return judged.clone();
        }
        let existing = self
            .interface
            .schema(key)
            .map(|s| self.original.schema(s.json()));
        let offered = self.offer_at(&format!("/schemas/{key}"));
        let judged = self.compare(offered.as_ref(), existing.as_ref());
        self.schema_verdicts
            .borrow_mut()
            .insert(key.to_owned(), judged.clone());
        judged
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

    /// Discover direct correspondence before any unordered branch asks for it.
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
        if !has_combinators
            || !self.relocated.keys().any(|key| !self.has_schema(key))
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
                            .is_some_and(|name| !renames::Proof::source_has_name(self, name))
                    })
                })
        {
            return Ok(());
        }

        self.direct_only = true;
        let sides = self.sides.get();
        for (binding, target) in bindings {
            let targets::Bound::Target(index, identity) = *target else {
                continue;
            };
            let projection = binding_projections
                .get(binding.key())
                .copied()
                .unwrap_or(index);
            self.judge(
                binding,
                index,
                projection,
                identity,
                renamed_parts.get(binding.key()),
                &mut Vec::new(),
            )?;
        }
        self.direct = self.schema_correspondences()?;
        self.direct_only = false;
        self.sides.set(sides);
        self.reached.clear();
        self.needed.clear();
        self.correspondences.take();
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
                            self.prepared.additional_method(data.path, data.method)
                    {
                        unassessed(why.code(), why.cause(), why.remedy().clone())?
                    } else {
                        unmatched(
                            "binding-data-unrecognized",
                            "The binding's data is not a target of this kind.",
                            Remedy::binding_data(""),
                        )?
                    }
                }
                targets::Bound::Absent => self.absent(
                    &binding,
                    candidates.remove(binding.key()).unwrap_or_default(),
                )?,
                targets::Bound::UnreadPathItem(needs) => {
                    let data = binding.data().expect("matched binding has target data");
                    let path = data
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let (message, remedy) = crate::needs::bound_path_item(path, &needs);
                    self.missing_files.extend(needs.resources.iter().cloned());
                    unassessed(crate::needs::PATH_ITEM_RESOURCE_MISSING, &message, remedy)?
                }
                targets::Bound::Target(index, identity) => {
                    let unit = &self.prepared.units[index];
                    let projection = binding_projections
                        .get(binding.key())
                        .copied()
                        .unwrap_or(index);
                    let entry = self.judge(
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
                                    projection.body_reason.as_deref(),
                                    &body_needs,
                                    "code",
                                )?);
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
                        let remedy = Remedy::resource(uri.clone());
                        self.missing_files.extend(needs.resources.iter().cloned());
                        notices.push(object(BTreeMap::from([
                            (
                                "code",
                                text(&crate::qualified("referenced-resource-missing"))?,
                            ),
                            (
                                "message",
                                remedy_message(&needs.sentence().unwrap_or_default(), &remedy)?,
                            ),
                            ("details", object(resource_details(&needs))?),
                        ]))?);
                    }
                    if unit.deprecated() {
                        notices.push(deprecation_notice(unit, true)?);
                    }
                    if let Some(Ok(projection)) = &self.projections[index] {
                        let proposal = entry
                            .get("proposal")
                            .map(|json| {
                                JsonValue::parse_with_limits(&json.0, crate::admitted_json_limits())
                            })
                            .transpose()
                            .map_err(limit)?;
                        let held = binding.data();
                        let effective = proposal
                            .as_ref()
                            .and_then(|p| p.get("data"))
                            .or_else(|| held.as_ref().map(JsonValue::view));
                        if let Ok(profile) = unit.pull_profile()
                            && let Some(map) = effective.and_then(|data| data.get("input"))
                            && map.kind() == JsonKind::Object
                            && !generated_map(map, projection, profile)
                            && let Some(notice) = self.unmapped_parameters(map, profile)?
                        {
                            notices.push(notice);
                        }
                        for dropped in &projection.dropped {
                            let mut details = BTreeMap::from([
                                ("in", text(dropped.location)?),
                                ("name", text(&dropped.name)?),
                            ]);
                            if let Some(rule) = dropped.rule {
                                details.insert("rule", text(rule)?);
                            }
                            let remedy = parameter_remedy(unit, dropped);
                            details.insert("remedy", Json::serde(&remedy.details()));
                            notices.push(object(BTreeMap::from([
                                ("code", text(&crate::qualified(projection::PARAMETER_LOSS))?),
                                (
                                    "message",
                                    remedy_message(&dropped.sentence(false), &remedy)?,
                                ),
                                ("details", object(details)?),
                            ]))?);
                        }
                        if let Some(data) = binding.data() {
                            for note in &projection.input_notes {
                                notices.push(input_notice(note, data.view(), "code")?);
                            }
                        }
                        for (code, message, remedy) in &projection.notes {
                            // A kept selector can read a different type under the same wildcard.
                            let wildcard_json = *code == "wildcard-response-json"
                                && binding
                                    .data()
                                    .as_ref()
                                    .and_then(|data| data.get("responseMedia"))
                                    .is_none_or(|m| {
                                        m.as_str()
                                            .and_then(crate::media::Media::parse)
                                            .is_some_and(|m| m.is("application", "json"))
                                    });
                            if wildcard_json
                                || matches!(
                                    *code,
                                    "paths-key-components"
                                        | "content-key-ignored"
                                        | "response-media-excluded"
                                        | "form-item-not-sendable"
                                        | "form-dynamic-member-excluded"
                                )
                            {
                                notices.push(object(BTreeMap::from([
                                    ("code", text(&crate::qualified(code))?),
                                    ("message", text(message)?),
                                ]))?);
                            } else if matches!(
                                *code,
                                "security-alternative-unavailable"
                                    | "response-key-ignored"
                                    | "text-body-type"
                            ) {
                                let remedy = remedy.clone().unwrap_or_else(|| {
                                    projection_notice_remedy(
                                        unit,
                                        code,
                                        self.options.caller_base_url,
                                    )
                                });
                                notices.push(object(BTreeMap::from([
                                    ("code", text(&crate::qualified(code))?),
                                    ("message", remedy_message(message, &remedy)?),
                                    ("details", remedy_details(&remedy)?),
                                ]))?);
                            }
                        }
                        cookie_context = projection.cookie_context;
                        let response_note = projection
                            .notes
                            .iter()
                            .find(|(code, _, _)| *code == "response-media-chosen");
                        if (!projection.part_choices.is_empty() || response_note.is_some())
                            && let Some(proposal) = &proposal
                        {
                            let proposed = proposal.get("data");
                            let original = binding.data();
                            if let Some((code, message, remedy)) = response_note
                                && let Some(selected) = proposed
                                    .and_then(|d| d.get("responseMedia"))
                                    .and_then(|m| m.as_str())
                                && projection
                                    .data
                                    .get("responseMedia")
                                    .and_then(|m| m.as_str())
                                    == Some(selected)
                                && original
                                    .as_ref()
                                    .and_then(|d| d.get("responseMedia"))
                                    .and_then(|m| m.as_str())
                                    != Some(selected)
                            {
                                let remedy = remedy.clone().unwrap_or_else(|| {
                                    projection_notice_remedy(
                                        unit,
                                        code,
                                        self.options.caller_base_url,
                                    )
                                });
                                notices.push(object(BTreeMap::from([
                                    ("code", text(&crate::qualified(code))?),
                                    ("message", remedy_message(message, &remedy)?),
                                    ("details", remedy_details(&remedy)?),
                                ]))?);
                            }
                            let proposed = proposed.and_then(|d| d.get("partMedia"));
                            let original = original.as_ref().and_then(|data| data.get("partMedia"));
                            for choice in &projection.part_choices {
                                check(self.control)?;
                                let for_member = |parts: Option<JsonRef<'_>>| {
                                    parts
                                        .and_then(|parts| parts.get(&choice.name))
                                        .and_then(|value| value.as_str())
                                        == Some(choice.media.as_str())
                                };
                                if for_member(proposed) && !for_member(original) {
                                    notices.push(object(BTreeMap::from([
                                        ("code", text(&crate::qualified("part-media-chosen"))?),
                                        ("message", text(&choice.message())?),
                                    ]))?);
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
                    notices.push(object(BTreeMap::from([
                        ("code", text(&crate::qualified("output-header-unexposed"))?),
                        ("message", remedy_message(&message, &remedy)?),
                        (
                            "details",
                            object(BTreeMap::from([
                                ("header", text(name)?),
                                ("remedy", Json::serde(&remedy.details())),
                            ]))?,
                        ),
                    ]))?);
                }
            }
            if let Some(context) = cookie_context {
                let remedy = cookie_remedy(context);
                notices.push(object(BTreeMap::from([
                    (
                        "code",
                        text(&crate::qualified("response-cookie-not-projected"))?,
                    ),
                    (
                        "message",
                        remedy_message(
                            &format!("{} {context}", projection::COOKIE_NOT_PROJECTED),
                            &remedy,
                        )?,
                    ),
                    ("details", remedy_details(&remedy)?),
                ]))?);
            }
            if let Some(reason) = self.unassessed_readers.get(binding.key()) {
                entry = reason.clone();
                self.expected.remove(binding.key());
            }
            if !notices.is_empty() {
                entry.insert("notices", array(notices)?);
            }
            entry.insert("binding", text(binding.key())?);
            let entry = object(entry)?;
            self.charge(&entry)?;
            self.existing.push(entry);
        }
        Ok(())
    }

    /// One notice naming the declared slots an authored map leaves out.
    fn unmapped_parameters(
        &self,
        map: JsonRef<'_>,
        profile: &analysis::Profile,
    ) -> Result<Option<Json>, Error> {
        let mut parameters = Vec::new();
        let mut names = Vec::new();
        let mut bytes = 0usize;
        for (location, declared) in &profile.parameters {
            check(self.control)?;
            let slots: BTreeSet<_> = map
                .get(location)
                .and_then(|v| v.members())
                .into_iter()
                .flatten()
                .filter_map(|slot| slot.name.as_str())
                .map(|name| {
                    if *location == "header" {
                        Cow::Owned(name.to_ascii_lowercase())
                    } else {
                        Cow::Borrowed(name)
                    }
                })
                .collect();
            for name in declared
                .keys()
                .filter(|name| !slots.contains(name.as_str()))
            {
                check(self.control)?;
                let name = profile.declared_name(location, name);
                let label = format!("{location} {}", crate::stop::quoted(name));
                let parameter = object(BTreeMap::from([
                    ("in", text(location)?),
                    ("name", text(name)?),
                ]))?;
                bytes = bytes.saturating_add(label.len() + parameter.0.len() + 2);
                self.room(bytes)?;
                names.push(label);
                parameters.push(parameter);
            }
        }
        let message = match names.as_slice() {
            [] => return Ok(None),
            [name] => format!("The member map leaves out the declared {name} parameter."),
            _ => format!(
                "The member map leaves out the declared parameters {}.",
                names.join(", ")
            ),
        };
        Ok(Some(object(BTreeMap::from([
            ("code", text(&crate::qualified("parameters-not-mapped"))?),
            (
                "message",
                remedy_message(&message, &Remedy::binding_data("/input"))?,
            ),
            (
                "details",
                object(BTreeMap::from([
                    ("parameters", array(parameters)?),
                    (
                        "remedy",
                        Json::serde(&Remedy::binding_data("/input").details()),
                    ),
                ]))?,
            ),
        ]))?))
    }

    /// Prefer matches in both directions. A new target can fit several old maps,
    /// and an old binding can fit several additions with the same input and output.
    fn rename_candidates(
        &self,
        bindings: &[(openbindings::Binding, targets::Bound)],
    ) -> Result<BTreeMap<String, Vec<String>>, Error> {
        let mut pairs = Vec::new();
        let mut old_best = BTreeMap::new();
        let mut new_best = BTreeMap::new();
        let contexts = std::cell::OnceCell::new();
        for (binding, target) in bindings {
            if !matches!(target, targets::Bound::Absent) {
                continue;
            }
            let Some(raw) = binding.data() else { continue };
            let Ok(data) = BindingData::read(raw.view()) else {
                continue;
            };
            let operation = binding.operation();
            let held = operation.input().map(|s| s.json());
            let additions = self
                .operations
                .iter()
                .map(|(key, (index, _))| (key, *index, false));
            let omissions = self
                .omitted_operations
                .iter()
                .map(|(key, index)| (key, *index, true));
            for (key, index, omitted) in additions.chain(omissions) {
                check(self.control)?;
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
                        && ((!omitted && self.reuse(&operation, index).0 == Verdict::Same)
                            || self.rename_slots_match(&operation, index, &contexts)?);
                if direct
                    || self
                        .mapped_candidate_with(binding, index, Some((&contexts, omitted)))?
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
        Ok(result)
    }

    fn rename_slots_match(
        &self,
        operation: &openbindings::Operation,
        index: usize,
        contexts: &RenameContexts,
    ) -> Result<bool, Error> {
        for output in [false, true] {
            if !self.compare_rename_slots(
                self.offered_slot(index, output).as_ref(),
                self.existing_slot(operation, output).as_ref(),
                contexts,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn compare_rename_slots(
        &self,
        offered: Option<&SchemaInput>,
        existing: Option<&SchemaInput>,
        contexts: &RenameContexts,
    ) -> Result<bool, Error> {
        let (Some(offer), Some(held)) = (offered, existing) else {
            return Ok(offered.is_none() == existing.is_none());
        };
        let (original, projected) = match contexts.get() {
            Some(pair) => pair,
            None => {
                let original =
                    renames::annotation_context(self.original.document().view(), self.control)?;
                let projected = renames::annotation_context(self.offered.view(), self.control)?;
                contexts.get_or_init(|| (original, projected))
            }
        };
        let offer_context = if offer.document().text().as_ptr() == self.offered.text().as_ptr() {
            projected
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
        Ok(identical_with_references_and_control(
            Some(&offer),
            Some(&held),
            &|_| false,
            &ComparisonLimits::default(),
            self.control,
        )
        .unwrap_or(false))
    }

    fn absent(
        &self,
        binding: &openbindings::Binding,
        candidates: Vec<String>,
    ) -> Result<BTreeMap<&'static str, Json>, Error> {
        let data = binding.data();
        let path = data
            .as_ref()
            .and_then(|d| d.get("path"))
            .and_then(|p| p.as_str())
            .unwrap_or_default();
        let method = data
            .as_ref()
            .and_then(|d| d.get("method"))
            .and_then(|m| m.as_str())
            .unwrap_or_default();
        let (mut message, remedy) =
            if let Some((message, remedy)) = self.prepared.missing_method(path, method) {
                (message.into(), remedy)
            } else {
                (
                    format!(
                        "The source has no operation at path {} and method {method}.",
                        crate::stop::quoted(path)
                    ),
                    Remedy::binding_data("/path"),
                )
            };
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
        let mut entry = unmatched("target-absent", &message, remedy.clone())?;
        if !candidates.is_empty() {
            let labels = candidates
                .iter()
                .map(|c| text(c))
                .collect::<Result<Vec<_>, _>>()?;
            entry.insert(
                "details",
                object(BTreeMap::from([
                    ("renameCandidates", array(labels)?),
                    ("remedy", Json::serde(&remedy.details())),
                ]))?,
            );
        }
        Ok(entry)
    }

    /// The old binding can realize this addition through its authored maps.
    /// Keep the remapped data for an alias that elects the same operation.
    fn mapped_candidate(
        &self,
        binding: &openbindings::Binding,
        index: usize,
    ) -> Result<Option<JsonValue>, Error> {
        self.mapped_candidate_with(binding, index, None)
    }

    fn mapped_candidate_with(
        &self,
        binding: &openbindings::Binding,
        index: usize,
        rename: Option<(&RenameContexts, bool)>,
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
        rename: Option<(&RenameContexts, bool)>,
    ) -> Result<Option<JsonValue>, Error> {
        let unit = &self.prepared.units[index];
        let (Ok(profile), Some(Ok(projection)), Some(raw)) = (
            unit.pull_profile(),
            &self.projections[index],
            binding.data(),
        ) else {
            return Ok(None);
        };
        let Ok(original) = BindingData::read(raw.view()) else {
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
                properties.get(member),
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
            || projects_authored_body(&mut data, profile, Some(projection))
            || data.part_media.is_some()
            || original.part_media.is_some()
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
        for output in [false, true] {
            let mapped = if output {
                data.output
                    .as_ref()
                    .map(|map| through::output(map, projection, &self.offered, index, scratch))
            } else {
                data.input
                    .filter(|map| !generated_map(*map, projection, profile))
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
            let held = self.existing_slot(&operation, output);
            let side = if let Some(schema) = offered {
                Some(
                    match renames::named(schema.view(), &self.names, scratch, self.control)? {
                        Some(named) => self.original.schema(named),
                        None => self.offered_context.schema(schema),
                    },
                )
            } else {
                None
            };
            if !rename.is_some_and(|(_, omitted)| omitted)
                && self.compare(side.as_ref(), held.as_ref()).0 == Verdict::Same
            {
                continue;
            }
            match rename {
                Some((contexts, _))
                    if self.compare_rename_slots(side.as_ref(), held.as_ref(), contexts)? => {}
                _ => return Ok(None),
            }
        }
        Ok(Some(fixed))
    }

    /// Judge one existing binding of target `index`, side by side.
    fn judge(
        &mut self,
        binding: &openbindings::Binding,
        target: usize,
        index: usize,
        identity: targets::Identity,
        renamed: Option<&JsonValue>,
        notices: &mut Vec<Json>,
    ) -> Result<BTreeMap<&'static str, Json>, Error> {
        let unit = &self.prepared.units[target];
        let held = binding.data().expect("matched binding has target data");
        let original = renamed.unwrap_or(&held);
        let data = match BindingData::read(original.view()) {
            Err(unacted) => {
                let crate::stop::Stop::Refused(refusal) =
                    crate::invocation::unacted_refusal(original.view(), unacted)
                else {
                    unreachable!("binding admission yields a refusal");
                };
                return unassessed(
                    refusal.code(),
                    &refusal.sentence(),
                    refusal.remedy().clone().stated(),
                );
            }
            Ok(data) => data,
        };
        let profile = match unit.pull_profile() {
            Ok(profile) => profile,
            Err(reason) => {
                if let Some(needs) = self.prepared.unread_path_item(unit.target().0) {
                    let (message, remedy) = crate::needs::bound_path_item(data.path, &needs);
                    return unassessed(crate::needs::PATH_ITEM_RESOURCE_MISSING, &message, remedy);
                }
                let (message, remedy) = explained(self.prepared, unit, reason.code, self.control)?;
                return unassessed(reason.code, &message, remedy);
            }
        };
        let body_slot = data
            .input
            .and_then(|map| Slot::read(map.get("body")?, true));
        if let Some((message, remedy)) = data.rest_body_mismatch(profile) {
            return unassessed("member-map-unusable", &message, remedy);
        }
        let form_choice = (profile.body_required || data.input.is_none() || body_slot.is_some())
            .then(|| {
                profile.body.as_ref()?.non_object_form_choice(
                    data.media,
                    profile.body_required,
                    || match body_slot {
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
            notices.push(object(BTreeMap::from([
                ("code", text(&crate::qualified("response-media-unmatched"))?),
                (
                    "details",
                    remedy_details(&Remedy::binding_data("/responseMedia"))?,
                ),
                (
                    "message",
                    remedy_message(
                        &format!("{message} Every call through the binding as written is refused."),
                        &Remedy::binding_data("/responseMedia"),
                    )?,
                ),
            ]))?);
        }
        if let Some((cause, remedy)) = profile
            .body
            .as_ref()
            .and_then(|body| body.excluded_choice(data.media, profile.body_required))
        {
            notices.push(object(BTreeMap::from([
                ("code", text(&crate::qualified(MEDIA_EXCLUDED))?),
                ("details", remedy_details(&remedy)?),
                ("message", text(&remedy.render(cause))?),
            ]))?);
        }
        let projection = match &self.projections[index] {
            Some(Ok(projection)) => projection,
            Some(Err(reason))
                if matches!(
                    reason.code,
                    FORM_NON_OBJECT | CHARSET_UNSENDABLE | "request-media-unchosen"
                ) && let Some((message, remedy)) = form_choice =>
            {
                return unassessed(FORM_NON_OBJECT, &message, remedy);
            }
            Some(Err(reason))
                if matches!(
                    reason.code,
                    FORM_CONTENT_TYPE | FORM_HEADER | FORM_PART | projection::FORM_UNIMPLEMENTED
                ) && let Some(parts) = data.part_media
                    && let Some(body) = &profile.body =>
            {
                let described = if let Some((sent, mut form)) = body.elect(data.media) {
                    let multipart = crate::media::Media::parse(sent)
                        .is_some_and(|m| m.is("multipart", "form-data"));
                    form.part_media = Some(parts);
                    part_entries(Some(parts))
                        .find_map(|(name, choice)| {
                            crate::form::check_part_media(form, multipart, name, choice)
                                .err()
                                .map(|why| {
                                    (
                                        why,
                                        Remedy::binding_data(format!(
                                            "/partMedia/{}",
                                            crate::request::pointer_token(name)
                                        )),
                                    )
                                })
                        })
                        .or_else(|| {
                            body.form_defect(data.media, Some(parts))
                                .map(|d| (d.sentence, d.remedy))
                        })
                        .or_else(|| {
                            body.form_unprojected(data.media, Some(parts))
                                .map(|message| (message, reason.remedy.clone()))
                        })
                } else {
                    None
                };
                if let Some((message, remedy)) = described {
                    return unassessed(reason.code, &message, remedy);
                }
                let (message, remedy) = explained(self.prepared, unit, reason.code, self.control)?;
                return unassessed(reason.code, &message, remedy);
            }
            Some(Err(reason)) => {
                return match &reason.message {
                    Some(message) => unassessed(reason.code, message, reason.remedy.clone()),
                    None => {
                        let (message, needs) = explain_with_resources(
                            self.prepared,
                            unit,
                            reason.code,
                            self.control,
                            false,
                        )?;
                        let remedy = needs.resources.first().map_or_else(
                            || reason.remedy.clone(),
                            |uri| Remedy::resource(uri.clone()),
                        );
                        unassessed(reason.code, &message, remedy)
                    }
                };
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
            let reason = projection
                .body_reason
                .as_deref()
                .unwrap_or("Pull cannot represent the saved request body.");
            return unassessed(
                projection::BODY_LOSS,
                reason,
                Remedy::implementation("the declared request body"),
            );
        }
        let mut proposal = Proposal {
            form_choice,
            ..Proposal::default()
        };
        if !matches!(body_slot, Some(Slot::Member(_)))
            && let Some((message, remedy)) = &proposal.form_choice
        {
            let message = message.to_string();
            let remedy = remedy.clone();
            proposal.unassessed(FORM_NON_OBJECT, message, remedy);
        }
        if renamed.is_some() {
            proposal.data = Some(original.text().to_owned());
            proposal.change(Change::Dangerous);
        }
        let chosen = projection.data.get("media").and_then(|m| m.as_str());
        let keeps_media = |data: &BindingData<'_>| {
            data.media
                .zip(profile.body.as_ref())
                .is_some_and(|(media, body)| body.applies_chosen(media, chosen))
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
                        .zip(profile.body.as_ref())
                        .is_some_and(|(media, body)| {
                            part_entries(data.part_media).any(|(name, choice)| {
                                body.matches_part_media(Some(media), name, choice)
                            })
                        });
                let fixed = with_authored(
                    original.view(),
                    projection.data.view(),
                    keep_media,
                    keeps_response(&data),
                    &part_media_for_pull(
                        &data,
                        projection,
                        profile,
                        if keep_media { data.media } else { chosen },
                    ),
                )?;
                Some(
                    JsonValue::parse_with_limits(fixed, crate::admitted_json_limits())
                        .map_err(limit)?,
                )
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
                    return unassessed(
                        "binding-repair-unavailable",
                        "Pull cannot preserve the input at every renamed path slot with a member map.",
                        Remedy::binding_data("/input/path"),
                    );
                };
                Some(fixed)
            }
        };
        let (raw, data) = if let Some(fixed) = &retargeted {
            self.room(fixed.text().len())?;
            proposal.change(Change::Dangerous);
            proposal.data = Some(fixed.text().to_owned());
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
                .zip(profile.body.as_ref())
                .is_some_and(|(media, body)| body.matches(media));
        let own_response = keeps_response(&data);
        let media = if authored_media || other_key {
            data.media
        } else {
            chosen
        };
        let parts = part_media_for_pull(&data, projection, profile, media);
        let body_unjudged = if proposal.form_choice.is_some() {
            let required = match (body_slot, operation.input()) {
                (Some(Slot::Member(member)), Some(input)) => input
                    .json()
                    .get("required")
                    .and_then(|r| r.elements())
                    .is_some_and(|mut names| names.any(|name| name.as_str() == Some(member))),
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
        let projected_response = projection
            .data
            .get("responseMedia")
            .and_then(|v| v.as_str());
        // The input side is pull's when its member map is one pull writes.
        let written = data
            .input
            .filter(|map| generated_map(*map, projection, profile));
        let written = written.or_else(|| {
            if !projection.authored_body || data.input.is_some() {
                return None;
            }
            let range_parts = data.part_media.is_some()
                && profile.body.as_ref().is_some_and(|body| {
                    body.selection(data.media)
                        .is_some_and(|selected| body.range_only_selection(selected))
                });
            (operation.input().is_none() || range_parts)
                .then(|| projection.data.get("input"))
                .flatten()
        });
        let generated = written.filter(|_| body_unjudged.is_none());
        if let Some(map) = generated {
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
                return unassessed(
                    "binding-repair-unavailable",
                    "After the path rename, the next pull would treat the repaired member map as generated and change its input member names or slots.",
                    Remedy::binding_data("/input/path"),
                );
            }
            let current = meaningful(raw.view(), authored_media, own_response)?.semantic_eq(
                &meaningful(projection.data.view(), authored_media, own_response)?,
            ) == Some(true)
                && part_entries(data.part_media).collect::<BTreeMap<_, _>>() == parts;
            if !current {
                proposal.data = Some(with_authored(
                    raw.view(),
                    projection.data.view(),
                    authored_media,
                    own_response,
                    &parts,
                )?);
                // A changed constant changes every request, whatever the input's change.
                if constants_changed(map, projection.data.get("input")) {
                    proposal.change(Change::Dangerous);
                }
            }
            // The input is judged around the members whose schema the projection does not
            // carry whole.
            let judged = self.judge_slot(&operation, index, false);
            let side = through::Side {
                text: std::borrow::Cow::Borrowed(&projection.input),
                value: self
                    .offered
                    .at(&format!("/operations/u{index}/input"))
                    .ok_or_else(|| {
                        Error::new(
                            ErrorKind::Limit,
                            "result-limit",
                            crate::Remedy::implementation_limit("result_bytes"),
                        )
                    })?
                    .to_owned(),
                unjudged: projection
                    .lossy_members
                    .iter()
                    .map(|member| (member.clone(), Why::Lossy))
                    .collect(),
                whole: false,
            };
            let (reached, needed) = self.judge_side(
                &operation,
                false,
                &side,
                judged,
                &mut proposal,
                &projection.input_needs,
            )?;
            if proposal.data.is_some() && proposal.input.is_none() {
                proposal.change(Change::Dangerous);
            }
            if needed {
                self.needed.extend(reached.iter().cloned());
            }
            self.reached.extend(reached);
        } else {
            // The author's map, repaired where the wire now requires it, is judged through
            // itself: the input it gives the target now is the input pull would write.
            let repaired = match self.repair_wire(
                raw.view(),
                &data,
                profile,
                projection,
                own_response,
                !matches!(identity, targets::Identity::Template),
            )? {
                Some(fixed) => match checked_repair(&fixed, profile) {
                    Ok(value) => {
                        proposal.change(Change::Dangerous);
                        proposal.data = Some(fixed);
                        Some(Some(value))
                    }
                    Err((message, remedy)) => {
                        proposal.unassessed(
                            "binding-repair-unavailable",
                            String::from(message),
                            remedy,
                        );
                        None
                    }
                },
                None => Some(None),
            };
            if let Some(repaired) = repaired {
                let map = match &repaired {
                    Some(fixed) => fixed.get("input").filter(|m| m.kind() == JsonKind::Object),
                    None => data.input,
                };
                match map {
                    // A repair of a binding passing its input as the native request leaves it
                    // so; the repair is the proposal.
                    None if repaired.is_some() => {}
                    None => proposal.unassessed(
                        "input-not-mapped",
                        "The binding passes its input value as the native request; this implementation writes a member map, so it does not judge the operation's input.",
                        Remedy::binding_data("/input"),
                    ),
                    Some(map) => {
                        let side = through::input(
                            map,
                            projection,
                            profile,
                            &self.offered,
                            index,
                            body_unjudged,
                            &self.sides,
                        )?;
                        match side {
                            Ok(side) => {
                                let judged = self.judge_mapped(&operation, &side, false);
                                let (reached, needed) =
                                    self.judge_side(&operation, false, &side, judged, &mut proposal, &projection.input_needs)?;
                                if needed {
                                    self.needed.extend(reached.iter().cloned());
                                }
                                self.reached.extend(reached);
                            }
                            Err(message) => proposal.unassessed(
                                "input-map-not-assessed", message, Remedy::binding_data("/input"),
                            ),
                        }
                    }
                }
            }
        }
        // The output side is pull's when the binding adapts no response. An output member
        // map is judged through itself, as an input map is; `failure` maps other responses
        // to values pull does not project, so beside it only an output equal to what the
        // 2xx gives is judged.
        let failure = raw.get("failure").is_some();
        let keep_failure = || {
            Remedy::obi_document(format!(
                "/bindings/{}",
                crate::request::pointer_token(binding.key())
            ))
            .stated()
        };
        let offered = projection.output.is_some();
        let existing = operation.output().is_some();
        if own_response
            && data
                .response_media
                .as_ref()
                .is_some_and(|m| projected_response.is_some_and(|choice| choice != m.canonical()))
        {
            proposal.unassessed("output-adapted", "The binding selects a responseMedia other than the one pull projects, so pull leaves its output unjudged.",
Remedy::binding_data("/responseMedia"),
);
        } else if let Some(map) = &data.output {
            let side = through::output(map, projection, &self.offered, index, &self.sides)?;
            match side {
                Ok(side) if failure => {
                    let (verdict, leaves) = self.judge_mapped(&operation, &side, true);
                    if verdict != Verdict::Same {
                        proposal.unassessed("output-adapted", FAILURE, keep_failure());
                    }
                    self.reached.extend(leaves);
                }
                Ok(side) => {
                    let judged = self.judge_mapped(&operation, &side, true);
                    let (reached, needed) = self.judge_side(
                        &operation,
                        true,
                        &side,
                        judged,
                        &mut proposal,
                        &projection.output_needs,
                    )?;
                    if needed {
                        self.needed.extend(reached.iter().cloned());
                    }
                    self.reached.extend(reached);
                }
                Err(message) => {
                    proposal.unassessed("output-adapted", message, Remedy::binding_data("/output"))
                }
            }
        } else if failure {
            if self.judge_slot(&operation, index, true).0 != Verdict::Same {
                proposal.unassessed("output-adapted", FAILURE, keep_failure());
            }
        } else {
            match (existing, offered) {
                (false, false) => {}
                (false, true) => {
                    proposal.output = projection.output.clone();
                    proposal.change(Change::Dangerous);
                }
                (true, false) => {
                    proposal.remove_output = true;
                    proposal.change(Change::Breaking);
                }
                (true, true) => {
                    if proposal.change.is_none()
                        && proposal.data.is_none()
                        && proposal.unjudged.is_empty()
                        && let Some(uri) = &projection.external_output_reference
                        && operation.output().is_some_and(|output| {
                            let schema = output.json();
                            schema
                                .view()
                                .members()
                                .is_some_and(|members| members.len() == 1)
                                && schema.get("$ref").and_then(|r| r.as_str()) == Some(uri.as_str())
                        })
                    {
                        let resource = uri.split('#').next().unwrap_or(uri);
                        let remedy = Remedy::resource(crate::needs::without_userinfo(resource));
                        let uri = crate::stop::quoted(&crate::needs::display_uri(uri));
                        return judged_parts_current(
                            &format!(
                                "The whole output refers to {uri}. Pull can see changes to the reference or the response around it. It cannot see changes inside the external file."
                            ),
                            remedy,
                        );
                    }
                    let offered = self.offered_slot(index, true).expect("projected output");
                    let side = through::Side {
                        text: std::borrow::Cow::Borrowed(offered.schema().text()),
                        value: offered.schema().clone(),
                        unjudged: BTreeMap::new(),
                        whole: projection.output_lossy,
                    };
                    let judged = self.judge_slot(&operation, index, true);
                    let (reached, needed) = self.judge_side(
                        &operation,
                        true,
                        &side,
                        judged,
                        &mut proposal,
                        &projection.output_needs,
                    )?;
                    if needed {
                        self.needed.extend(reached.iter().cloned());
                    }
                    self.reached.extend(reached);
                }
            }
            if !existing && proposal.output.is_some() {
                let reached = self.reach(index, false, true);
                self.reached.extend(reached.iter().cloned());
                self.needed.extend(reached);
            }
        }
        if !self.direct_only && proposal.unjudged.is_empty() {
            self.expected
                .insert(binding.key().to_owned(), proposal.expected.clone());
        }
        let Some(change) = proposal.change else {
            // A binding passes the row 64 check only if every unassessed side was
            // successfully compared around the members pull cannot judge.
            let decisive = proposal
                .unjudged
                .iter()
                .find(|(reason, _, _)| *reason != ONLY_UNJUDGED_MEMBERS)
                .or_else(|| proposal.unjudged.first());
            return match decisive {
                Some((ONLY_UNJUDGED_MEMBERS, _, remedy)) => judged_parts_current(
                    &proposal.said("Pull found no difference outside the unjudged members."),
                    remedy.clone(),
                ),
                Some((reason, message, remedy)) => {
                    unassessed(reason, &proposal.said(message), remedy.clone())
                }
                None => Ok(BTreeMap::from([("status", text("current")?)])),
            };
        };
        self.edits_slots |= !self.direct_only
            && (proposal.input.is_some() || proposal.output.is_some() || proposal.remove_output);
        let message = proposal.said(&stale_said(
            held.view(),
            &operation,
            &proposal,
            identity,
            remove_selector,
            self.control,
        ));
        let mut fields = BTreeMap::new();
        if let Some(data) = proposal.data {
            self.room(data.len())?;
            fields.insert("data", Json(data));
        }
        for (name, schema) in [("input", &proposal.input), ("output", &proposal.output)] {
            if let Some(schema) = schema {
                self.room(schema.len())?;
                fields.insert(name, Json(schema.clone()));
            }
        }
        if proposal.remove_output {
            fields.insert("remove", array(vec![text("output")?])?);
        }
        Ok(BTreeMap::from([
            ("status", text("stale")?),
            ("change", text(change.label())?),
            ("proposal", object(fields)?),
            ("message", text(&message)?),
        ]))
    }

    /// Try the location move with the same input-independent constant checks a call uses.
    /// Fall back to the ordinary repair if the binding cannot be sent.
    fn repair_wire(
        &self,
        raw: JsonRef<'_>,
        data: &BindingData<'_>,
        profile: &analysis::Profile,
        projection: &Projection,
        keep_response: bool,
        exact: bool,
    ) -> Result<Option<String>, Error> {
        let moves = data
            .input
            .filter(|_| exact)
            .map(|map| moved_slots(map, profile))
            .unwrap_or_default();
        let repair = |moves: &MovedSlots<'_>| {
            wire(raw, data, profile, projection, keep_response, moves).map(|f| f.text())
        };
        let moved = if moves.is_empty() {
            None
        } else {
            repair(&moves).filter(|fixed| {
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

    /// Judge one side pull writes for a binding, `side`, against the operation's input or
    /// `output`, given their comparison `judged`, as the source-puller contract judges an
    /// entry: equal is current, different is stale with what pull would write now. A member
    /// the side leaves unjudged is judged around ([`Self::around`]): when only such members
    /// differ, the side stays unassessed, naming them; when a judged part differs, pull
    /// proposes the side with the operation's own schema at each of them, and the stale
    /// entry names them. An input pull writes anew with its data is proposed whole when
    /// nothing can be judged around what it left out, as the projection gives it.
    ///
    /// With the relocated keys the report relies on, and whether a proposal needs them too.
    fn judge_side(
        &self,
        operation: &openbindings::Operation,
        output: bool,
        side: &through::Side<'_>,
        (mut verdict, mut leaves): Judged,
        proposal: &mut Proposal,
        needs: &crate::needs::Needs,
    ) -> Result<(BTreeSet<String>, bool), Error> {
        if !self.direct_only && !side.whole && side.unjudged.is_empty() {
            proposal.expected[usize::from(output)] = Some(side.value.clone());
        }
        // A member pull has no schema for is never judged, even where it compares equal.
        let unseen = side.unjudged.values().any(|why| *why != Why::Lossy);
        let mut renamed_value = None;
        let mut renamed_targets = BTreeSet::new();
        if !unseen && let Some(held) = self.existing_slot(operation, output) {
            let alignment = self.align_refs(side.value.view(), held.schema().view())?;
            self.observe_refs(&alignment);
            if self.direct_only {
                return Ok((BTreeSet::new(), false));
            }
            if side.whole || !side.unjudged.is_empty() {
                // The name at a matched reference position is visible even when
                // some constraints of the referenced schema were unavailable.
                // Use it for additions without proposing a change to that schema.
            } else if verdict == Verdict::Same {
                self.active_renames
                    .borrow_mut()
                    .extend(alignment.retargeted);
            } else if let Some(message) = alignment.uncertainty() {
                self.active_renames
                    .borrow_mut()
                    .extend(alignment.retargeted);
                proposal.unassessed(
                    renames::AMBIGUOUS,
                    message,
                    Remedy::obi_document("/schemas").stated(),
                );
                return Ok((leaves, false));
            } else {
                if let Some(renamed) = self.compare_renamed(&side.value, &held, alignment)? {
                    if renamed.verdict == Verdict::Unassessed {
                        proposal.unassessed(
                            "comparison-unavailable",
                            COMPARISON,
                            Remedy::implementation("comparison of the held and offered schemas"),
                        );
                        return Ok((leaves, false));
                    }
                    verdict = renamed.verdict;
                    leaves = renamed.leaves;
                    renamed_targets.extend(renamed.pairs.iter().map(|(_, to)| to.clone()));
                    self.active_renames.borrow_mut().extend(renamed.pairs);
                    renamed_value = Some(renamed.value);
                }
            }
        }
        if self.direct_only {
            return Ok((BTreeSet::new(), false));
        }
        if verdict == Verdict::Same
            && !self.changed_sites.is_empty()
            && self
                .changed_sites
                .contains(&operation_slot(operation.key(), output))
        {
            verdict = Verdict::Different;
            renamed_value = None;
            renamed_targets.clear();
        }
        match verdict {
            Verdict::Same if !unseen => return Ok((leaves, false)),
            Verdict::Unassessed if side.whole || side.unjudged.is_empty() => {
                proposal.unassessed(
                    "comparison-unavailable",
                    COMPARISON,
                    Remedy::implementation("comparison of the held and offered schemas"),
                );
                return Ok((leaves, false));
            }
            _ => {}
        }
        let around = if side.whole {
            Some(Around::Unjudged(BTreeSet::new()))
        } else if side.unjudged.is_empty() {
            None
        } else {
            Some(self.around(operation, output, side)?)
        };
        let mut notes = unjudged_notes(&side.unjudged, output, proposal.form_choice.as_ref());
        let missing = || {
            let uri = needs.resources.first()?;
            let cause = needs.sentence()?;
            let remedy = Remedy::resource(uri.clone());
            Some((
                "referenced-resource-missing",
                cause.into(),
                if needs.bundling_requested() {
                    remedy.stated()
                } else {
                    remedy
                },
            ))
        };
        let (text, refs) = match around {
            None => {
                let value = renamed_value.unwrap_or_else(|| side.value.clone());
                let mut refs = through::refs(value.view(), &self.relocated);
                refs.retain(|key| !renamed_targets.contains(key));
                (value.text().to_owned(), refs)
            }
            Some(Around::Agrees(kept)) => {
                if let Some(note) = notes
                    .iter_mut()
                    .find(|(reason, _, _)| *reason == "schema-contract-not-projected")
                    && let Some(resource) = missing()
                {
                    *note = resource;
                }
                for (_, message, remedy) in notes {
                    proposal.unassessed(ONLY_UNJUDGED_MEMBERS, message, remedy);
                }
                return Ok((kept, false));
            }
            Some(Around::Ambiguous(kept, message)) => {
                proposal.unassessed(
                    renames::AMBIGUOUS,
                    message,
                    Remedy::obi_document("/schemas").stated(),
                );
                return Ok((kept, false));
            }
            Some(Around::Unjudged(kept)) => {
                if !notes.is_empty() {
                    proposal.unassessed(
                        "comparison-around-members-unavailable",
                        concat!(
                            "Pull could not compare the schemas around the unjudged members. ",
                            "Schema comparison allows 128 levels of nesting and reserves up to 64 MiB for intermediate storage."
                        ),
                        Remedy::implementation("comparison of the held and offered schemas"),
                    );
                } else if let Some((reason, message, remedy)) = missing().filter(|_| side.whole) {
                    proposal.unassessed(reason, message, remedy);
                } else {
                    let message = if output {
                        OUTPUT_NOT_PROJECTED
                    } else {
                        INPUT_NOT_PROJECTED
                    };
                    proposal.unassessed(
                        "schema-contract-not-projected",
                        message,
                        Remedy::implementation("the declared schema constraints"),
                    );
                }
                if let Some(note) = notes
                    .iter_mut()
                    .find(|(reason, _, _)| *reason == "schema-contract-not-projected")
                    && let Some(resource) = missing()
                {
                    *note = resource;
                }
                for (reason, message, remedy) in notes {
                    proposal.unassessed(reason, message, remedy);
                }
                return Ok((leaves.into_iter().chain(kept).collect(), false));
            }
            Some(Around::Differs(text, refs)) => {
                for (reason, message, remedy) in notes {
                    proposal.unassessed(reason, message, remedy);
                }
                (text, refs)
            }
        };
        proposal.change(self.classify_slot(operation, output, side)?);
        if output {
            proposal.output = Some(text);
        } else {
            proposal.input = Some(text);
        }
        // A proposed side relies on every schema it reaches.
        Ok((projection::closure(refs, &self.relocated), true))
    }

    /// Judge `side` around the members it leaves unjudged: compare it with the operation's
    /// input or `output` with each such member's schema set to `{}` on both, so a difference
    /// there decides nothing. The operation's schema must be an object whose members can be
    /// told apart ([`through::rewrite`]).
    fn around(
        &self,
        operation: &openbindings::Operation,
        output: bool,
        side: &through::Side<'_>,
    ) -> Result<Around, Error> {
        let existing = if output {
            operation.output()
        } else {
            operation.input()
        };
        // A proposal must preserve the held body's contract. Without its own property
        // schema it may have constraints that cannot be copied into the projected input.
        if side.unjudged.iter().any(|(member, why)| {
            matches!(why, Why::NonObjectForm { .. })
                && existing.as_ref().is_none_or(|schema| {
                    schema
                        .json()
                        .get("properties")
                        .and_then(|p| p.get(member))
                        .is_none()
                })
        }) {
            return Ok(Around::Unjudged(BTreeSet::new()));
        }
        let Some(existing) = existing.map(|s| s.json()) else {
            let refs = through::refs(side.value.view(), &self.relocated);
            return Ok(Around::Differs(side.text.to_string(), refs));
        };
        let existing = existing.view();
        let members: BTreeSet<&str> = side.unjudged.keys().map(String::as_str).collect();
        let blank = |schema: JsonRef<'_>| through::rewrite(schema, &members, |_| Some("{}".into()));
        let (Some(offered), Some(held)) = (blank(side.value.view()), blank(existing)) else {
            return Ok(Around::Unjudged(BTreeSet::new()));
        };
        through::charge(&self.sides, offered.len() + held.len())?;
        let parse = |text: &str| {
            JsonValue::parse_with_limits(text.as_bytes(), crate::admitted_json_limits()).map_err(
                |_| {
                    Error::new(
                        ErrorKind::Limit,
                        "pull-result-limit",
                        crate::Remedy::implementation_limit("result_bytes"),
                    )
                },
            )
        };
        let mut offered = parse(&offered)?;
        let held = self.original.schema(parse(&held)?);
        let (mut verdict, mut leaves) = self.compare(
            Some(&self.offered_context.schema(offered.clone())),
            Some(&held),
        );
        let alignment = self.align_refs(offered.view(), held.schema().view())?;
        self.observe_refs(&alignment);
        let mut renamed_targets = BTreeSet::new();
        if verdict == Verdict::Same {
            self.active_renames
                .borrow_mut()
                .extend(alignment.retargeted);
        } else if let Some(message) = alignment.uncertainty() {
            self.active_renames
                .borrow_mut()
                .extend(alignment.retargeted);
            return Ok(Around::Ambiguous(leaves, message));
        } else {
            if let Some(renamed) = self.compare_renamed(&offered, &held, alignment)? {
                if renamed.verdict == Verdict::Unassessed {
                    return Ok(Around::Unjudged(leaves));
                }
                verdict = renamed.verdict;
                leaves = renamed.leaves;
                renamed_targets.extend(renamed.pairs.iter().map(|(_, to)| to.clone()));
                self.active_renames.borrow_mut().extend(renamed.pairs);
                offered = renamed.value;
            }
        }
        match verdict {
            Verdict::Same => Ok(Around::Agrees(leaves)),
            Verdict::Unassessed => Ok(Around::Unjudged(leaves)),
            Verdict::Different => {
                let held = |member: &str| existing.get("properties")?.get(member);
                let projected = |member: &str| side.value.get("properties")?.get(member);
                let text = through::rewrite(offered.view(), &members, |member| {
                    held(member)
                        .or_else(|| projected(member))
                        .map(|schema| schema.text().to_owned())
                })
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::Limit,
                        "pull-result-limit",
                        crate::Remedy::implementation_limit("result_bytes"),
                    )
                })?;
                through::charge(&self.sides, text.len())?;
                // What it relies on: the judged parts, and each member left unjudged that it
                // keeps as projected, which the operation does not declare.
                let mut refs = through::refs(offered.view(), &self.relocated);
                refs.retain(|key| !renamed_targets.contains(key));
                for member in &members {
                    if held(member).is_none()
                        && let Some(kept) = projected(member)
                    {
                        refs.extend(through::refs(kept, &self.relocated));
                    }
                }
                Ok(Around::Differs(text, refs))
            }
        }
    }

    /// The old operation is the target contract, the projection its candidate
    /// realization. The SDK chooses the inclusion direction for the slot.
    fn schema_change(
        &self,
        direction: Direction,
        held: &SchemaInput,
        offered: &SchemaInput,
    ) -> Result<Change, Error> {
        #[cfg(test)]
        self.compared.set(self.compared.get() + 1);
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(1_000_000_000);
        let result = compare_with_control(direction, held, offered, &limits, self.control);
        check(self.control)?;
        Ok(
            if result.is_ok_and(|answer| answer.verdict() == Compatibility::Incompatible) {
                Change::Breaking
            } else {
                Change::Dangerous
            },
        )
    }

    fn classify_slot(
        &self,
        operation: &openbindings::Operation,
        output: bool,
        side: &through::Side<'_>,
    ) -> Result<Change, Error> {
        let key = (
            operation.key().to_owned(),
            output,
            side.text.to_string(),
            side.unjudged.keys().cloned().collect(),
        );
        if let Some(change) = self.classified.borrow().get(&key) {
            return Ok(*change);
        }
        let Some(held) = self.existing_slot(operation, output) else {
            return Ok(Change::Dangerous);
        };
        let (held, offered) = if side.whole {
            return Ok(Change::Dangerous);
        } else if side.unjudged.is_empty() {
            (held, self.offered_context.schema(side.value.clone()))
        } else {
            // The proposal preserves these members. Compare only the evidence
            // pull judged, in the two original reference contexts.
            let skip = side.unjudged.keys().map(String::as_str).collect();
            let blank = |v: &JsonValue| through::rewrite(v.view(), &skip, |_| Some("{}".into()));
            let (Some(old), Some(new)) = (blank(held.schema()), blank(&side.value)) else {
                return Ok(Change::Dangerous);
            };
            through::charge(&self.sides, old.len().saturating_add(new.len()))?;
            let parse = |s: String| {
                JsonValue::parse_with_limits(s, crate::admitted_json_limits()).map_err(|_| {
                    Error::new(
                        ErrorKind::Limit,
                        "pull-result-limit",
                        crate::Remedy::implementation_limit("result_bytes"),
                    )
                })
            };
            (
                self.original.schema(parse(old)?),
                self.offered_context.schema(parse(new)?),
            )
        };
        let direction = if output {
            Direction::Output
        } else {
            Direction::Input
        };
        let change = self.schema_change(direction, &held, &offered)?;
        self.classified.borrow_mut().insert(key, change);
        Ok(change)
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
                return self.omit_profile(key, unit, reason.code, reason.remedy.clone());
            }
            (Err(failure), _) => {
                return self.omit_profile(
                    key,
                    unit,
                    failure.code,
                    profile_remedy(unit, failure.code),
                );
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
                BTreeMap::from([("binding", text(&format!("bindings/{binding_key}"))?)]),
            );
        }
        let mut data = projection.data.clone();
        let losses = projection.losses.clone();
        let dropped = projection.dropped.clone();
        let unsent_constants = projection.unsent_constants.clone();
        let octets = projection.octets.clone();
        let urlencoded = projection.urlencoded;
        let legacy_binary = projection.legacy_binary.clone();
        let mut schema_needs = projection.input_needs.clone();
        schema_needs.extend(&projection.output_needs);
        let body_reason = projection.body_reason.clone();
        let notes = projection.notes.clone();
        let request_media_note = projection.request_media_note.clone();
        let input_notes = projection.input_notes.clone();
        let part_choices = projection.part_choices.clone();
        let cookie_context = projection.cookie_context;
        let other_success_headers = projection.other_success_headers;
        let mut reached = self.reach(index, true, true);
        reached.retain(|key| !self.names.contains_key(key));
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
                self.operations.insert(key.to_owned(), (index, operation));
                self.needed.extend(reached.iter().cloned());
                (key.to_owned(), false)
            }
            Some(existing) => {
                let mut matched = None;
                if existing.key() != key {
                    for (old, _) in unmatched.iter().filter(|(b, target)| {
                        matches!(target, targets::Bound::Absent)
                            && b.operation_key() == existing.key()
                    }) {
                        if let Some(fixed) = self.mapped_candidate(old, index)? {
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
                    self.reached.extend(reached.iter().cloned());
                } else {
                    match self.reuse(&existing, index) {
                        (Verdict::Same, leaves) => self.reached.extend(leaves),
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
            self.reached.extend(reached);
        }
        let binding = object(BTreeMap::from([
            ("operation", text(&realized)?),
            ("source", text(self.source)?),
            ("data", Json(data.text().to_owned())),
        ]))?;
        self.bindings.insert(binding_key.clone(), binding);
        let mut entry = BTreeMap::from([
            ("binding", text(&binding_key)?),
            ("operation", text(&realized)?),
        ]);
        if unit.deprecated() {
            entry.insert("notices", array(vec![deprecation_notice(unit, false)?])?);
        }
        if reused {
            entry.insert("reused", Json::boolean(true));
        }
        if !notes.is_empty()
            || request_media_note.is_some()
            || !input_notes.is_empty()
            || !part_choices.is_empty()
            || !losses.is_empty()
            || !legacy_binary.is_empty()
            || unit.key_note.is_some()
        {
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
                let remedy = Remedy::description(format!("{}/operationId", unit.source_ref));
                entries.push(object(BTreeMap::from([
                    (
                        "reasonCode",
                        text(&crate::qualified("operation-id-not-used"))?,
                    ),
                    ("message", remedy_message(&note, &remedy)?),
                    ("details", remedy_details(&remedy)?),
                ]))?);
            }
            for note in &input_notes {
                entries.push(input_notice(note, data.view(), "reasonCode")?);
            }
            if let Some((message, remedy)) = request_media_note {
                entries.push(object(BTreeMap::from([
                    (
                        "reasonCode",
                        text(&crate::qualified("request-media-chosen"))?,
                    ),
                    ("message", remedy_message(&message, &remedy)?),
                    ("details", remedy_details(&remedy)?),
                ]))?);
            }
            for (code, message, remedy) in notes {
                if matches!(
                    code,
                    projection::DEFAULT_ONLY
                        | projection::DEFAULT_RESPONSE
                        | "wildcard-response-json"
                        | "paths-key-components"
                        | "content-key-ignored"
                        | "response-media-excluded"
                        | "form-item-not-sendable"
                        | "form-dynamic-member-excluded"
                ) {
                    entries.push(object(BTreeMap::from([
                        ("reasonCode", text(&crate::qualified(code))?),
                        ("message", text(&message)?),
                    ]))?);
                    continue;
                }
                let remedy = remedy.unwrap_or_else(|| {
                    projection_notice_remedy(unit, code, self.options.caller_base_url)
                });
                entries.push(object(BTreeMap::from([
                    ("reasonCode", text(&crate::qualified(code))?),
                    ("message", remedy_message(&message, &remedy)?),
                    ("details", remedy_details(&remedy)?),
                ]))?);
            }
            for choice in &part_choices {
                entries.push(object(BTreeMap::from([
                    ("reasonCode", text(&crate::qualified("part-media-chosen"))?),
                    ("message", text(&choice.message())?),
                ]))?);
            }
            for name in &legacy_binary {
                let message = format!(
                    "The string schema for form member {} defaults to text/plain in this OpenAPI edition. For raw binary data, omit type from that schema and use contentMediaType (OA31-078, OA31-079).",
                    crate::stop::quoted(name),
                );
                entries.push(object(BTreeMap::from([
                    (
                        "reasonCode",
                        text(&crate::qualified("form-legacy-binary-format"))?,
                    ),
                    ("message", text(&message)?),
                    ("details", object(BTreeMap::from([("name", text(name)?)]))?),
                ]))?);
            }
            for code in &losses {
                // Each parameter left out, or kept as a member in place of a constant, is
                // disclosed by itself, naming the parameter and its location.
                let parameters = match *code {
                    projection::PARAMETER_LOSS => Some((&dropped, false)),
                    projection::CONSTANT_LOSS => Some((&unsent_constants, true)),
                    _ => None,
                };
                if *code == projection::OCTETS_LOSS {
                    for (name, projection) in &octets {
                        use crate::form::Projected::*;
                        let null = match projection {
                            Base64 { nullable: true }
                            | Base64Items {
                                nullable: true,
                                nullable_items: false,
                            } => " A null member contributes nothing.",
                            Base64Items {
                                nullable: false,
                                nullable_items: true,
                            } => " A null item contributes nothing.",
                            Base64Items {
                                nullable: true,
                                nullable_items: true,
                            } => " A null member or item contributes nothing.",
                            _ => "",
                        };
                        entries.push(object(BTreeMap::from([
                            ("reasonCode", text(&crate::qualified(code))?),
                            ("message", text(&format!(
                                "The form member {} takes canonical Base64. {}{null} Its other schema constraints are left out.",
                                crate::stop::quoted(name), if urlencoded {
                                    "The URL-encoded field sends the Base64 text (OA31-085, OA30-020)."
                                } else {
                                    "The multipart part sends the decoded octets (OA31-073)."
                                }
                            ))?),
                            ("details", object(BTreeMap::from([("name", text(name)?)]))?),
                        ]))?);
                    }
                    continue;
                }
                if let Some((parameters, constant)) = parameters {
                    for parameter in parameters {
                        let mut details = BTreeMap::from([
                            ("in", text(parameter.location)?),
                            ("name", text(&parameter.name)?),
                        ]);
                        if let Some(rule) = parameter.rule {
                            details.insert("rule", text(rule)?);
                        }
                        let remedy = parameter_remedy(unit, parameter);
                        details.insert("remedy", Json::serde(&remedy.details()));
                        entries.push(object(BTreeMap::from([
                            ("reasonCode", text(&crate::qualified(code))?),
                            (
                                "message",
                                remedy_message(&parameter.sentence(constant), &remedy)?,
                            ),
                            ("details", object(details)?),
                        ]))?);
                    }
                    continue;
                }
                // A schema left out, or an optional body none can be sent under, names
                // what the references it depends on need.
                if *code == projection::BODY_LOSS {
                    let needs = crate::needs::of_body(
                        &self.prepared.document,
                        &unit.operation,
                        self.prepared.kind,
                        self.control,
                    )?;
                    entries.push(body_loss_notice(
                        unit,
                        body_reason.as_deref(),
                        &needs,
                        "reasonCode",
                    )?);
                    self.missing_files.extend(needs.resources);
                    continue;
                }
                if matches!(
                    *code,
                    projection::DEFAULT_RESPONSE | projection::DEFAULT_ONLY
                ) {
                    entries.push(object(BTreeMap::from([
                        ("reasonCode", text(&crate::qualified(code))?),
                        ("message", text(projection::loss_message(code))?),
                    ]))?);
                    continue;
                }
                let needs = match *code {
                    projection::SCHEMA_LOSS => Some(schema_needs.clone()),
                    _ => None,
                };
                let mut message = projection::loss_message(code).to_owned();
                if let Some(cause) = needs.as_ref().and_then(|n| n.sentence()) {
                    message = cause.into();
                } else if *code == projection::HEADERS_LOSS
                    && let Some(context) = cookie_context
                {
                    message = format!("{} {context}", projection::COOKIE_NOT_PROJECTED);
                    if other_success_headers {
                        message.push_str(" The operation's output also leaves out the other declared success response headers.");
                    }
                }
                let code = if *code == projection::SCHEMA_LOSS
                    && needs
                        .as_ref()
                        .is_some_and(|needs| !needs.resources.is_empty())
                {
                    "referenced-resource-missing"
                } else {
                    code
                };
                let mut details = needs.as_ref().map_or_else(BTreeMap::new, resource_details);
                if code == projection::SCHEMA_LOSS
                    && let Some(needs) = needs.as_ref().filter(|needs| needs.omitted_constraint())
                    && let Some(pointer) = needs.pointer()
                {
                    details.insert("declaration", text(pointer)?);
                    entries.push(object(BTreeMap::from([
                        ("reasonCode", text(&crate::qualified(code))?),
                        ("message", text(&message)?),
                        ("details", object(details)?),
                    ]))?);
                    continue;
                }
                let remedy = needs
                    .as_ref()
                    .and_then(|n| n.resources.first())
                    .map(|uri| {
                        let remedy = Remedy::resource(uri.clone());
                        if needs.as_ref().is_some_and(|n| n.bundling_requested()) {
                            remedy.stated()
                        } else {
                            remedy
                        }
                    })
                    .unwrap_or_else(|| match code {
                        projection::HEADERS_LOSS => {
                            if let Some(context) = cookie_context.filter(|_| !other_success_headers)
                            {
                                cookie_remedy(context)
                            } else {
                                Remedy::binding_data("/output/header")
                            }
                        }
                        projection::SERVER_LOSS => Remedy::context("/server/baseUrl"),
                        projection::MEDIA_LOSS => {
                            Remedy::implementation("projection of the declared response media")
                        }
                        projection::SCHEMA_LOSS => {
                            needs.as_ref().and_then(|n| n.pointer()).map_or_else(
                                || Remedy::implementation("projection of the omitted schema"),
                                |at| Remedy::description(at.to_owned()),
                            )
                        }
                        projection::CALLBACKS_LOSS => Remedy::implementation("OpenAPI callbacks"),
                        _ => unreachable!("separately reported projection losses"),
                    });
                if let Some(needs) = needs {
                    if needs.omitted_constraint()
                        && let Some(pointer) = needs.pointer()
                    {
                        details.insert("declaration", text(pointer)?);
                    }
                    self.missing_files.extend(needs.resources.iter().cloned());
                }
                details.insert("remedy", Json::serde(&remedy.details()));
                entries.push(object(BTreeMap::from([
                    ("reasonCode", text(&crate::qualified(code))?),
                    ("message", remedy_message(&message, &remedy)?),
                    ("details", object(details)?),
                ]))?);
            }
            entry.insert("lossy", array(entries)?);
        }
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.added.push(entry);
        Ok(())
    }
    /// Whether the offered operation's input and output equal those of the existing one it
    /// would realize, with the relocated keys the comparisons rely on.
    fn reuse(&self, existing: &openbindings::Operation, index: usize) -> Judged {
        let mut leaves = BTreeSet::new();
        let verdicts = [false, true].map(|output| {
            let (verdict, kept) = self.compare(
                self.offered_slot(index, output).as_ref(),
                self.existing_slot(existing, output).as_ref(),
            );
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
        let mut offered = BTreeMap::from([("input", Json(projection.input.clone()))]);
        if let Some(output) = &projection.output {
            offered.insert("output", Json(output.clone()));
        }
        let remedy = Remedy::obi_document(format!(
            "/operations/{}",
            crate::request::pointer_token(existing.key())
        ));
        let entry = BTreeMap::from([
            ("status", text("conflict")?),
            ("reasonCode", text(&crate::qualified("operation-conflict"))?),
            ("message", remedy_message(CONFLICT, &remedy)?),
            ("details", remedy_details(&remedy)?),
            ("item", text(&format!("operations/{key}"))?),
            ("existing", text(&format!("operations/{}", existing.key()))?),
            ("offered", object(offered)?),
        ]);
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.omitted.push(entry);
        Ok(())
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
        let remedy = Remedy::obi_document(format!(
            "/schemas/{}",
            crate::request::pointer_token(schema)
        ));
        let entry = BTreeMap::from([
            ("status", text("conflict")?),
            ("reasonCode", text(&crate::qualified("schema-conflict"))?),
            ("message", remedy_message(SCHEMA_CONFLICT, &remedy)?),
            ("details", remedy_details(&remedy)?),
            ("item", text(&format!("operations/{key}"))?),
            ("existing", text(&format!("schemas/{schema}"))?),
            ("offered", Json(offered)),
        ]);
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.omitted.push(entry);
        Ok(())
    }
    /// What a report says of a target this implementation has no profile or projection
    /// for: the reason's message ([`profile_message`]), followed by what the target's
    /// declarations show of it: the parameter a list holds twice, what makes each security
    /// alternative unusable, and what the declarations it depends on need that this
    /// implementation was not given.
    fn omit_profile(
        &mut self,
        key: Option<&str>,
        unit: &analysis::Unit,
        reason: &str,
        remedy: Remedy,
    ) -> Result<(), Error> {
        let (message, needs) =
            explain_with_resources(self.prepared, unit, reason, self.control, true)?;
        self.missing_files.extend(needs.resources.iter().cloned());
        let remedy = if let Some(uri) = needs.resources.first() {
            Remedy::resource(uri.clone())
        } else if let Some(pointer) = needs.pointer().filter(|_| {
            matches!(
                reason,
                "header-parameter-unusable"
                    | "content-parameter-unusable"
                    | "parameter-style-unusable"
                    | "security-alternative-unusable"
                    | "security-scheme-excluded"
            )
        }) {
            Remedy::description(pointer.to_owned())
        } else {
            remedy
        };
        self.omit_with_details(
            key,
            reason,
            &message,
            unit,
            remedy,
            resource_details(&needs),
        )
    }

    /// An implementation-unsupported omission of one target, or an exclusion when a kind
    /// rule leaves it out ([`EXCLUSIONS`]), which names that rule.
    fn omit(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
        remedy: Remedy,
    ) -> Result<(), Error> {
        self.omit_with_details(key, reason, message, unit, remedy, BTreeMap::new())
    }
    /// An omission with the evidence for its cause alongside the target.
    fn omit_with_details(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
        remedy: Remedy,
        mut details: BTreeMap<&'static str, Json>,
    ) -> Result<(), Error> {
        // A reason several rules decide names the one that applies to this target.
        let excluded = match exclusion(reason) {
            Some((rule, _)) => Some(self.rule(unit, reason, rule)?),
            None => None,
        };
        if matches!(
            reason,
            "operation-description-unavailable"
                | "response-declaration-unusable"
                | analysis::DECLARATION_UNUSABLE
        ) && let Err(cause) = unit.operation.describe()
            && let Some(at) = cause.location()
        {
            details.insert("declaration", text(&at.pointer)?);
        }
        if reason == FORM_CONTENT_TYPE
            && let Ok(profile) = unit.pull_profile()
            && let Some(body) = &profile.body
            && body
                .form_defect(None, None)
                .is_some_and(|defect| defect.needs_part_media)
        {
            details.insert("partMediaRequired", Json::boolean(true));
        }
        details.insert("target", text(&unit.source_ref)?);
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
            details.insert("class", text(class.as_str())?);
        }
        details.insert("remedy", Json::serde(&remedy.details()));
        let mut entry = BTreeMap::from([
            (
                "status",
                text(if excluded.is_some() && reason != MEDIA_UNUSABLE {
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
                })?,
            ),
            ("reasonCode", text(&crate::qualified(reason))?),
            ("message", remedy_message(message, &remedy)?),
            ("details", object(details)?),
        ]);
        if let Some(rule) = excluded {
            entry.insert("rule", text(rule)?);
        }
        if let Some(key) = key {
            entry.insert("item", text(&format!("operations/{key}"))?);
            if let Some(existing) = self.interface.operation_identified_by(key) {
                entry.insert("existing", text(&format!("operations/{}", existing.key()))?);
            }
        }
        let entry = object(entry)?;
        self.charge(&entry)?;
        self.omitted.push(entry);
        Ok(())
    }
    /// The rule that leaves `unit` out for `reason`, whose first rule is `first`: of the
    /// rules a reason may come from, the one that applies to the target.
    fn rule(
        &self,
        unit: &analysis::Unit,
        reason: &str,
        first: &'static str,
    ) -> Result<&'static str, Error> {
        if let Err(failure) = unit.pull_profile()
            && failure.code == reason
            && let Some(rule) = failure.rule
        {
            return Ok(rule);
        }
        if let Some((rule, _, _)) =
            analysis::unusable_parameter(&unit.operation, reason, self.control)?
        {
            return Ok(rule);
        }
        Ok(match reason {
            // The 3.0 kind's own rule replaces OA31-084 (OA30-019).
            FORM_PART if self.prepared.kind == crate::Kind::OpenApi30 => "OA30-019",
            _ => first,
        })
    }
    /// The operation a pull adds for target `index`: the Operation Object's documentation,
    /// the natural input and the output the success responses yield.
    fn operation(&self, index: usize) -> Result<Json, Error> {
        let unit = &self.prepared.units[index];
        let Some(Ok(projection)) = &self.projections[index] else {
            return Err(Error::new(
                ErrorKind::Limit,
                "result-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            ));
        };
        let metadata = &unit.metadata;
        let mut fields = BTreeMap::new();
        if let Some(description) = &metadata.description {
            fields.insert("description", text(description)?);
        }
        if unit.deprecated() {
            fields.insert("deprecated", Json::boolean(true));
        }
        if let Some(tags) = &metadata.tags {
            fields.insert(
                "tags",
                array(tags.iter().map(|t| text(t)).collect::<Result<_, _>>()?)?,
            );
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
                let named = renames::named(schema, &self.names, &self.sides, self.control)?;
                fields.insert(
                    side,
                    Json(named.map_or_else(|| original.clone(), |v| v.text().to_owned())),
                );
            }
        }
        object(fields)
    }

    /// Account for conflicting evidence before writing any schema proposal. Pairs reached
    /// through another pair's schema are observed once, so cycles do not repeat work.
    fn schema_correspondences(&self) -> Result<renames::Correspondences, Error> {
        let mut matches = self.correspondences.borrow().clone();
        let mut pending: Vec<_> = matches.pairs().collect();
        let mut scanned = BTreeSet::new();
        pending.extend(
            self.reached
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
                && let Some(base) =
                    crate::server::sole_loopback(&profile.servers, self.options.limits.target_bytes)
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
                "The only effective server for {scope} is {base}, on this machine. The description came from {origin}."
            );
            if self.options.caller_base_url {
                message.push_str(CALLER_BASE_URL);
            }
            let operations = array(
                units
                    .into_iter()
                    .map(|u| Json(u.binding.text().to_owned()))
                    .collect(),
            )?;
            let notice = object(BTreeMap::from([
                ("code", text(&crate::qualified("loopback-server"))?),
                ("message", text(&message)?),
                (
                    "details",
                    object(BTreeMap::from([("targets", operations)]))?,
                ),
            ]))?;
            written = written.saturating_add(notice.0.len());
            self.room(written)?;
            notices.push(notice);
        }
        let entry = object(BTreeMap::from([
            ("source", text(self.source)?),
            ("status", text("current")?),
            ("notices", array(notices)?),
        ]))?;
        self.charge(&entry)?;
        self.existing.push(entry);
        Ok(())
    }

    fn change_outside_uncertain_refs(
        &self,
        offered: &SchemaInput,
        held: &SchemaInput,
        alignment: &renames::Alignment<'_>,
    ) -> Result<bool, Error> {
        let (left, right) = alignment.without_uncertain_refs(
            offered.schema().view(),
            held.schema().view(),
            &self.sides,
            self.control,
        )?;
        let left = left.map(|schema| self.offered_context.schema(schema));
        let right = right.map(|schema| self.original.schema(schema));
        Ok(self
            .compare_accounting(
                left.as_ref().or(Some(offered)),
                right.as_ref().or(Some(held)),
                &BTreeSet::from([String::new()]),
                &ComparisonLimits::default(),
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
            .reached
            .iter()
            .map(|key| (key.clone(), key.clone()))
            .collect();
        work.extend(self.active_renames.borrow().iter().cloned());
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
                        Remedy::obi_document("/schemas").stated(),
                    )?,
                ));
                continue;
            }
            let offered = self
                .offer_at(&format!("/schemas/{from}"))
                .expect("relocated schema");
            let held = self.original.schema(old_schema.json());
            let (mut verdict, mut leaves) =
                same_named.unwrap_or_else(|| self.compare(Some(&offered), Some(&held)));
            let mut renamed = None;
            let alignment = self.align_refs(offered.schema().view(), held.schema().view())?;
            if verdict == Verdict::Same {
                work.extend(alignment.retargeted);
            } else {
                if let Some(message) = alignment.uncertainty() {
                    if self.change_outside_uncertain_refs(&offered, &held, &alignment)? {
                        verdict = Verdict::Different;
                    } else {
                        work.extend(alignment.retargeted);
                        schemas.push((
                            from,
                            to,
                            unassessed(
                                renames::AMBIGUOUS,
                                &message,
                                Remedy::obi_document("/schemas").stated(),
                            )?,
                        ));
                        continue;
                    }
                }
                if let Some(side) = self.compare_renamed(offered.schema(), &held, alignment)? {
                    verdict = side.verdict;
                    leaves = side.leaves.clone();
                    if verdict != Verdict::Unassessed {
                        work.extend(side.pairs.iter().cloned());
                    }
                    renamed = Some(side);
                }
            }
            if verdict == Verdict::Same
                && !self.changed_sites.is_empty()
                && self.changed_sites.contains(&format!("/schemas/{to}"))
            {
                verdict = Verdict::Different;
                renamed = None;
            }
            work.extend(leaves.into_iter().map(|key| (key.clone(), key)));
            let entry = match verdict {
                Verdict::Different if relocated.lossy => unassessed(
                    "schema-contract-not-projected",
                    &relocated.needs.sentence().unwrap_or_else(|| {
                        "Pull cannot represent all constraints of the held schema.".into()
                    }),
                    Remedy::implementation("the declared schema constraints"),
                )?,
                Verdict::Same => BTreeMap::from([("status", text("current")?)]),
                Verdict::Unassessed => unassessed(
                    "comparison-unavailable",
                    COMPARISON,
                    Remedy::implementation("comparison of the held and offered schemas"),
                )?,
                Verdict::Different => {
                    let (schema, refs) = if let Some(side) = &renamed {
                        let mut refs = through::refs(side.value.view(), &self.relocated);
                        for (_, to) in &side.pairs {
                            refs.remove(to);
                        }
                        (side.value.text(), refs)
                    } else {
                        (relocated.schema.as_str(), relocated.refs.clone())
                    };
                    let after = renamed
                        .as_ref()
                        .map_or(offered.schema(), |side| &side.value)
                        .view();
                    let mut change = Change::Dangerous;
                    for (direction, uses) in
                        [(Direction::Input, &inputs), (Direction::Output, &outputs)]
                    {
                        if uses.contains(&from) {
                            change = change.max(self.schema_change(direction, &held, &offered)?);
                        }
                    }
                    let message =
                        schema_differences("The proposed schema", &old_schema, after, self.control);
                    let refs = projection::closure(refs, &self.relocated);
                    self.room(schema.len())?;
                    let proposal = object(BTreeMap::from([("schema", Json(schema.to_owned()))]))?;
                    work.extend(refs.iter().map(|key| (key.clone(), key.clone())));
                    self.needed.extend(refs);
                    BTreeMap::from([
                        ("status", text("stale")?),
                        ("change", text(change.label())?),
                        ("proposal", proposal),
                        ("message", text(&message)?),
                    ])
                }
            };
            schemas.push((from, to, entry));
        }
        Ok(schemas)
    }

    fn added_schemas(&self) -> Result<BTreeMap<String, Json>, Error> {
        let mut added_schemas = BTreeMap::new();
        for key in &self.needed {
            if !self.has_schema(key)
                && let Some(relocated) = self.relocated.get(key)
            {
                let schema = self
                    .offered
                    .at(&format!("/schemas/{key}"))
                    .expect("relocated schema");
                let named = renames::named(schema, &self.names, &self.sides, self.control)?;
                added_schemas.insert(
                    key.clone(),
                    Json(named.map_or_else(|| relocated.schema.clone(), |v| v.text().to_owned())),
                );
            }
        }
        Ok(added_schemas)
    }

    fn finish(
        mut self,
        mut schemas: Vec<SchemaEntry>,
        added_schemas: BTreeMap<String, Json>,
        limit: usize,
    ) -> Result<PullResult, Error> {
        self.loopback_servers()?;
        schemas.sort_by(|a, b| a.1.cmp(&b.1));
        for (_, key, mut entry) in schemas {
            entry.insert("schema", text(&key)?);
            let entry = object(entry)?;
            self.charge(&entry)?;
            self.existing.push(entry);
        }
        let paths = self.prepared.document.root().get("paths");
        for (path, item) in paths.iter().flat_map(|p| p.members().into_iter().flatten()) {
            check(self.control)?;
            if !path.starts_with('/') {
                continue;
            }
            let Some(needs) = crate::needs::path_item(&self.prepared.document, &item) else {
                continue;
            };
            let Some(uri) = needs.resources.first() else {
                continue;
            };
            let remedy = Remedy::resource(uri.clone());
            self.missing_files.extend(needs.resources.iter().cloned());
            let mut details = resource_details(&needs);
            details.insert("path", text(path)?);
            details.insert("target", text(&item.location().pointer)?);
            let reference = item.get("$ref").expect("Path Item reference");
            details.insert("declaration", text(&reference.location().pointer)?);
            details.insert("remedy", Json::serde(&remedy.details()));
            let message = format!(
                "Pull could not read the Path Item at {}. {}",
                crate::stop::quoted(path),
                needs.sentence().unwrap_or_default()
            );
            let entry = object(BTreeMap::from([
                ("status", text("implementation-unsupported")?),
                (
                    "reasonCode",
                    text(&crate::qualified(crate::needs::PATH_ITEM_RESOURCE_MISSING))?,
                ),
                ("message", remedy_message(&message, &remedy)?),
                ("details", object(details)?),
            ]))?;
            self.charge(&entry)?;
            self.omitted.push(entry);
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
                        let entry = object(BTreeMap::from([
                            ("status", text("invalid")?),
                            ("reasonCode", text(&crate::qualified(code))?),
                            ("message", remedy_message(&message, &remedy)?),
                            (
                                "details",
                                object(BTreeMap::from([
                                    ("target", text(&target)?),
                                    ("class", text("unusable")?),
                                    ("remedy", Json::serde(&remedy.details())),
                                ]))?,
                            ),
                        ]))?;
                        self.charge(&entry)?;
                        self.omitted.push(entry);
                    }
                }
            }
        }
        for name in &self.prepared.webhooks {
            let target = format!("/webhooks/{}", crate::request::pointer_token(name));
            let remedy = Remedy::description("/paths").stated();
            let entry = object(BTreeMap::from([
                ("status", text("excluded")?),
                ("reasonCode", text(&crate::qualified("webhook-excluded"))?),
                (
                    "message",
                    text(&format!(
                        "The webhook {} describes requests the API makes. Only a Paths operation can be a binding target (OA31-025). Use an operation declared under paths.",
                        crate::stop::quoted(name)
                    ))?,
                ),
                ("rule", text(WEBHOOK_RULE)?),
                (
                    "details",
                    object(BTreeMap::from([
                        ("target", text(&target)?),
                        ("remedy", Json::serde(&remedy.details())),
                    ]))?,
                ),
            ]))?;
            self.charge(&entry)?;
            self.omitted.push(entry);
        }
        let mut additions = BTreeMap::new();
        if !self.operations.is_empty() {
            additions.insert(
                "operations",
                members(
                    self.operations
                        .iter()
                        .map(|(key, (_, value))| (key.as_str(), value)),
                )?,
            );
        }
        if !added_schemas.is_empty() {
            additions.insert("schemas", map(&added_schemas)?);
        }
        if !self.bindings.is_empty() {
            additions.insert("bindings", map(&self.bindings)?);
        }
        let additions = object(additions)?;
        if additions.0.len() > limit {
            return Err(Error::new(
                ErrorKind::Limit,
                "pull-result-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            ));
        }
        let exhaustive = self.prepared.exhaustive && self.missing_files.is_empty();
        let limitation = if exhaustive {
            None
        } else {
            let limitation = limitation(self.prepared, &self.missing_files)?;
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
        // Entries were charged as they were written, so building stops early; the whole
        // encoded report, with its keys, arrays and separators, is held to the budget too.
        let report = object(report)?;
        if report.0.len() > limit {
            return Err(Error::new(
                ErrorKind::Limit,
                "pull-report-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            ));
        }
        let result = object(BTreeMap::from([
            ("additions", additions),
            ("report", report),
        ]))?;
        // The only parse of the result; every part above was encoded once.
        JsonValue::parse_owned_with_limits(
            result.0.into_bytes(),
            self.options.document_json_limits.unwrap_or_default(),
        )
        .ok()
        .and_then(|result| PullResult::from_json(result).ok())
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Limit,
                "result-limit",
                crate::Remedy::implementation_limit("result_bytes"),
            )
        })
    }
}

/// What a report, and a call's refusal, says of a target this implementation has no profile
/// or projection for: the reason's message ([`profile_message`]), followed by what the
/// target's declarations show of it: the parameter a list holds twice, the declaration a
/// kind rule makes unusable, what makes each security alternative unusable, the request
/// media or form at fault, the client's own diagnostic for a target it cannot describe, and
/// what the declarations it depends on need that this implementation was not given.
pub(crate) fn explained(
    prepared: &analysis::Prepared,
    unit: &analysis::Unit,
    reason: &str,
    control: &dyn WorkControl,
) -> Result<(Message, Remedy), Error> {
    let (message, needs) = explain_with_resources(prepared, unit, reason, control, false)?;
    let remedy = needs.resources.first().map_or_else(
        || {
            if reason == crate::server::URL_UNUSABLE && prepared.caller_base_url {
                Remedy::context("/server/baseUrl").stated()
            } else if let Some(pointer) = needs.pointer().filter(|_| {
                matches!(
                    reason,
                    "header-parameter-unusable"
                        | "content-parameter-unusable"
                        | "parameter-style-unusable"
                        | "security-alternative-unusable"
                        | "security-scheme-excluded"
                )
            }) {
                Remedy::description(pointer.to_owned())
            } else {
                profile_remedy(unit, reason)
            }
        },
        |uri| Remedy::resource(uri.clone()),
    );
    Ok((message, remedy))
}

fn explain_with_resources(
    prepared: &analysis::Prepared,
    unit: &analysis::Unit,
    reason: &str,
    control: &dyn WorkControl,
    omitting: bool,
) -> Result<(Message, crate::needs::Needs), Error> {
    let document = &prepared.document;
    let operation = &unit.operation;
    let mut needs = crate::needs::of_target(document, operation, prepared.kind, control)?;
    if reason == "operation-description-unavailable"
        && let Some(cause) = needs.sentence()
    {
        return Ok((cause, needs));
    }
    let mut message = unit
        .pull_profile()
        .err()
        .filter(|failure| failure.code == reason)
        .and_then(|failure| failure.message.as_deref())
        .cloned()
        .unwrap_or_else(|| Message::from(profile_message(reason)));
    if reason == crate::server::URL_UNUSABLE && !omitting && prepared.caller_base_url {
        message.push_str(crate::server::BASE_REPAIR);
    }
    let mut add = |said: &Message| {
        message.push_str(" ");
        message.push(said);
    };
    let mut part_media_omission = false;
    match reason {
        "operation-responses-absent" => {
            if let Some(reference) = operation.value().get("$ref")
                && let Some(spelling) = reference.as_str()
            {
                return Ok((
                    Message::from(r#"The Operation Object holds "$ref": "#)
                        .value(crate::stop::quoted(&crate::needs::display_uri(spelling)))
                        .fixed(concat!(
                            ", which OpenAPI 3.0 does not define there, so it is ",
                            "ignored and the operation lacks its required responses ",
                            "field (OA30-009).",
                        )),
                    needs,
                ));
            }
        }
        "path-dot-segment-unusable" => {
            let path = operation.path();
            let cause = if path.contains('\\') {
                "a backslash".into()
            } else {
                let segment = path
                    .split('/')
                    .find(|s| {
                        matches!(
                            s.to_ascii_lowercase().replace("%2e", ".").as_str(),
                            "." | ".."
                        )
                    })
                    .unwrap_or_default();
                Message::from("the dot segment ").value(crate::stop::quoted(segment))
            };
            return Ok((
                Message::from("The Paths key ")
                    .value(crate::stop::quoted(path))
                    .fixed(" contains ")
                    .part(&cause)
                    .fixed(
                        ", which the URL parser changes. No binding can call this path (OA31-027).",
                    ),
                needs,
            ));
        }
        analysis::PARAMETER_REPEATED => {
            if let Some(repeated) = analysis::repeated(document, operation, control)? {
                add(&repeated.sentence());
            }
        }
        analysis::TEMPLATE_UNMATCHED | analysis::DECLARATION_UNUSABLE => {
            if let Some(defect) = analysis::declaration_defect(document, operation, control)? {
                return Ok((defect.sentence, needs));
            } else if let Ok(d) = operation.describe()
                && let Some(said) = analysis::unmatched_template(operation.path(), &d.parameters)
            {
                return Ok((said, needs));
            }
        }
        "response-media-key-unusable" => {
            if let Ok(description) = operation.describe() {
                for response in &description.responses {
                    if let Some(content) = response.declaration.target.get("content")
                        && let Some((key, _)) = content
                            .members()
                            .into_iter()
                            .flatten()
                            .find(|(key, _)| crate::media::ResponseMedia::key(key).is_none())
                    {
                        return Ok((
                            Message::from("Response ")
                                .value(&response.status)
                                .fixed(" declares the unusable media key ")
                                .value(crate::stop::quoted(key))
                                .fixed(" (OA31-105)."),
                            Default::default(),
                        ));
                    }
                }
            }
        }
        "response-declaration-unusable" => {
            if let Err(diagnostic) = operation.describe()
                && let Some(said) = analysis::response_defect(document, operation, &diagnostic)
            {
                return Ok((said.into(), needs));
            }
        }
        "security-alternative-unusable" | "security-scheme-excluded" | "security-unimplemented" => {
            if let Some((said, pointer)) =
                analysis::unusable_security(document, operation, reason, control)?
            {
                add(&said);
                needs.deciding_pointer(pointer);
            }
        }
        _ => {}
    }
    if let Some((_, said, pointer)) = analysis::unusable_parameter(operation, reason, control)? {
        needs.deciding_pointer(pointer);
        return Ok((said, needs));
    }
    // The request media or form at fault, by the target's profile.
    if let Ok(profile) = unit.pull_profile()
        && let Some(body) = &profile.body
    {
        if let Some(issue) = body
            .form_schema_issue(None)
            .filter(|issue| issue.reason == reason)
        {
            return Ok((issue.message.clone(), needs));
        }
        match reason {
            FORM_MISPLACED_DIALECT => {
                if let Some(defect) = body
                    .form_defect(None, None)
                    .filter(|d| d.rule == "OA31-019")
                {
                    return Ok((defect.sentence, needs));
                }
            }
            FORM_ENCODING => {
                if let Some(defect) = body.form_defect(None, None) {
                    return Ok((defect.sentence, needs));
                }
            }
            FORM_CONTENT_TYPE | FORM_HEADER | FORM_PART | projection::FORM_UNIMPLEMENTED => {
                match body.form_defect(None, None) {
                    Some(defect) => {
                        part_media_omission = omitting && defect.needs_part_media;
                        add(&defect.sentence);
                    }
                    None => {
                        if let Some(said) = body.form_unprojected(None, None) {
                            add(&said);
                        }
                    }
                }
            }
            CHARSET_UNSENDABLE => {
                if let Some(key) = body.unsendable_charset() {
                    add(&Message::from("The first such key is ")
                        .value(crate::stop::quoted(key))
                        .fixed("."));
                }
            }
            "request-media-unchosen" | MEDIA_UNUSABLE => return Ok((body.unchosen(None), needs)),
            "request-media-unimplemented" => add(&Message::from(concat!(
                "The client cannot read one of its keys as a media type, ",
                "such as one holding * in a token; the keys are ",
            ))
            .part(&body.keys())
            .fixed(".")),
            _ => {}
        }
    }
    if let Some(sentence) = needs.sentence() {
        add(&sentence);
    }
    if part_media_omission {
        message.push_str(" No binding is written for this operation (OA31-078).");
    }
    Ok((message, needs))
}

/// The rule of the kinds that leaves webhooks out of the targets; the 3.0 kind
/// incorporates it.
const WEBHOOK_RULE: &str = "OA31-025";

/// The declaration or setting that a refusal about this target asks the reader to change.
pub(crate) fn profile_remedy(unit: &analysis::Unit, reason: &str) -> Remedy {
    if let Ok(profile) = unit.pull_profile()
        && let Some(body) = &profile.body
    {
        if let Some(issue) = body
            .form_schema_issue(None)
            .filter(|issue| issue.reason == reason)
        {
            return issue.remedy.clone();
        }
        if matches!(
            reason,
            FORM_CONTENT_TYPE | FORM_HEADER | FORM_PART | FORM_ENCODING | FORM_MISPLACED_DIALECT
        ) && let Some(defect) = body.form_defect(None, None)
        {
            return defect.remedy;
        }
    }
    if let Some(remedy) = unit
        .pull_profile()
        .err()
        .filter(|failure| failure.code == reason)
        .and_then(|failure| failure.remedy.as_deref())
    {
        return remedy.clone();
    }
    let pointer = match reason {
        "path-key-unusable" | "path-dot-segment-unusable" | "ambiguous-path-item-merge" => unit
            .source_ref
            .rsplit_once('/')
            .map_or(unit.source_ref.as_str(), |(path, _)| path)
            .to_owned(),
        crate::server::URL_UNUSABLE => format!("{}/servers", unit.source_ref),
        "operation-responses-absent" | "response-declaration-unusable" => {
            format!("{}/responses", unit.source_ref)
        }
        analysis::PARAMETER_REPEATED => {
            format!("{}/parameters", unit.source_ref)
        }
        analysis::QUERY_BODY_EXCLUDED => {
            return Remedy::description(format!(
                "{}/requestBody",
                unit.operation.value().location().pointer
            ))
            .stated();
        }
        "request-media-empty" => format!("{}/requestBody/content", unit.source_ref),
        "request-media-unchosen" => return Remedy::binding_data("/media").stated(),
        "server-profile-unimplemented" => {
            return Remedy::implementation("the declared server profile");
        }
        "security-alternative-unusable" | "security-scheme-excluded" => {
            return Remedy::description(scheme_pointer(unit));
        }
        "security-unimplemented" => {
            return Remedy::implementation("the declared security alternative");
        }
        "request-media-unimplemented" => {
            return Remedy::implementation("the declared request media");
        }
        _ => unit
            .operation
            .describe()
            .err()
            .and_then(|cause| cause.location().map(|at| at.pointer.clone()))
            .unwrap_or_else(|| unit.source_ref.clone()),
    };
    Remedy::description(pointer)
}

/// What a report says of a target this implementation has no profile or projection for, by
/// its reason: a reason a kind rule decides names that rule ([`exclusion`]); a reason that
/// may come from a kind rule or from this implementation says so; and any other reason is
/// this implementation's alone.
pub(crate) fn profile_message(reason: &str) -> &'static str {
    if let Some((_, message)) = exclusion(reason) {
        return message;
    }
    KIND_RULES
        .iter()
        .find(|(ruled, _)| *ruled == reason)
        .map_or(PROFILE_UNSUPPORTED, |(_, message)| message)
}

/// The reasons a kind rule or this implementation may give for leaving a target out, with
/// what the report says of each.
const KIND_RULES: [(&str, &str); 5] = [
    (
        "request-media-empty",
        "The required request body declares no content key. Add a media type to its content map (OA31-033).",
    ),
    (
        "operation-description-unavailable",
        "This implementation could not read a declaration the operation depends on.",
    ),
    (
        "server-profile-unimplemented",
        "No effective server can be used: each is one this implementation cannot send to, or one a kind rule makes unusable.",
    ),
    (
        crate::projection::FORM_UNIMPLEMENTED,
        "No body is offered under the required request body's form media.",
    ),
    (
        "security-unimplemented",
        "No security alternative is one this implementation can use: each needs a client certificate it does not hold, or a scheme it does not implement.",
    ),
];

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
    if let Some(data) = &proposal.data
        && let Ok(new) =
            JsonValue::parse_with_limits(data.as_bytes(), crate::admitted_json_limits())
    {
        said.push(data_changes(raw, new.view(), identity));
        for (name, choice) in part_entries(raw.get("partMedia")) {
            if new.get("partMedia").and_then(|p| p.get(name)?.as_str()) != Some(choice) {
                said.push(format!(
                    "The previous partMedia choice for {} was {}.",
                    crate::stop::quoted(name),
                    crate::stop::quoted(choice)
                ));
            }
        }
        if remove_selector
            && let Some(selected) = raw.get("responseMedia").and_then(|s| s.as_str())
            && new.get("responseMedia").is_none()
        {
            said.push(format!(
                "A fresh pull writes no responseMedia here because every success media type projects the same output. Pull proposes removing responseMedia {}.",
                crate::stop::quoted(selected)
            ));
        }
        if let Some(selected) = new.get("responseMedia").and_then(|s| s.as_str())
            && raw.get("responseMedia").and_then(|s| s.as_str()) != Some(selected)
        {
            said.push(format!(
                "Pull proposes responseMedia {} to select that media type for successful response content (OA31-105).",
                crate::stop::quoted(selected)
            ));
        }
    }
    for (side, schema, existing) in [
        ("input", &proposal.input, operation.input()),
        ("output", &proposal.output, operation.output()),
    ] {
        if let Some(schema) = schema
            && let Ok(new) =
                JsonValue::parse_with_limits(schema.as_bytes(), crate::admitted_json_limits())
        {
            said.push(schema_changes(side, existing.as_ref(), new.view(), control));
        }
    }
    if proposal.remove_output {
        said.push(
            "The source now gives no value from the operation's success responses, so its output would be removed."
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
    let members: Vec<String> = ["media", "partMedia", "responseMedia", "arrayFormat"]
        .into_iter()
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
    for location in ["path", "query", "header", "cookie"] {
        let slots = |map: Option<JsonRef<'_>>| -> Vec<(String, JsonValue)> {
            map.and_then(|m| m.get(location))
                .and_then(|l| l.members())
                .into_iter()
                .flatten()
                .filter_map(|slot| Some((slot.name.as_str()?.to_owned(), slot.value.to_owned())))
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
    reason: Option<&str>,
    needs: &crate::needs::Needs,
    code_field: &'static str,
) -> Result<Json, Error> {
    let message = if let Some(cause) = needs.sentence() {
        cause.into()
    } else if let Some(reason) = reason {
        format!("{reason} Pull leaves the optional request content out of the operation's input.")
    } else {
        projection::loss_message(projection::BODY_LOSS).to_owned()
    };
    let remedy = if let Some(uri) = needs.resources.first() {
        let remedy = Remedy::resource(uri.clone());
        if needs.bundling_requested() {
            remedy.stated()
        } else {
            remedy
        }
    } else if let Some(pointer) = needs.pointer() {
        Remedy::description(pointer.to_owned())
    } else {
        unit.pull_profile()
            .ok()
            .and_then(|p| p.body.as_ref())
            .and_then(|body| {
                body.form_schema_issue(None)
                    .map(|issue| issue.remedy.clone())
                    .or_else(|| body.form_defect(None, None).map(|defect| defect.remedy))
            })
            .unwrap_or_else(|| {
                Remedy::description(format!("{}/requestBody/content", unit.source_ref))
            })
    };
    let mut details = resource_details(needs);
    if needs.omitted_constraint()
        && let Some(pointer) = needs.pointer()
    {
        details.insert("declaration", text(pointer)?);
    }
    details.insert("remedy", Json::serde(&remedy.details()));
    object(BTreeMap::from([
        (code_field, text(&crate::qualified(projection::BODY_LOSS))?),
        ("message", remedy_message(&message, &remedy)?),
        ("details", object(details)?),
    ]))
}

fn deprecation_notice(unit: &analysis::Unit, include_target: bool) -> Result<Json, Error> {
    let (path, _) = unit.target();
    let mut notice = BTreeMap::from([
        ("code", text(&crate::qualified("deprecated-operation"))?),
        (
            "message",
            text(&format!(
                "The source marks {} {path} deprecated.",
                unit.operation.method().as_str()
            ))?,
        ),
    ]);
    if include_target {
        notice.insert("details", Json(unit.binding.text().to_owned()));
    }
    object(notice)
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
                            crate::stop::quoted(&format!(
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
                    if (through::annotation(key) || matches!(key, "$schema" | "discriminator"))
                        && a.get(key).is_some()
                        && schema_position(&path)
                    {
                        continue;
                    }
                    let token = key.replace('~', "~0").replace('/', "~1");
                    work.push((format!("{path}/{token}"), a.get(key), b.get(key)));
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
                        .filter_map(|n| n.as_str().map(str::to_owned))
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
                            crate::stop::quoted(&path)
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
                        crate::stop::quoted(&path)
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
        message.push_str(r#" "nullable" is not a JSON Schema keyword, so it has no effect in this schema; a type that lists "null" admits null."#);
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
            return member.value.as_str() == Some(PAYLOAD_MEMBER);
        }
        member.value.members().is_some_and(|mut slots| {
            slots.all(|slot| {
                let Some(name) = slot.name.as_str() else {
                    return false;
                };
                if slot.value.kind() == JsonKind::Object {
                    return slot.value.get("const").is_some()
                        && match projected_slot(projected, location, name) {
                            Some(written) => written.kind() == JsonKind::Object,
                            None => !profile.declares(location, name),
                        };
                }
                let Some(member) = slot.value.as_str() else {
                    return false;
                };
                let qualified = format!("{location}_{name}");
                member == name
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

/// Whether adopting the projected member map changes a constant every request carries: a
/// constant slot added, removed, replaced by a member, or of another value.
fn constants_changed(map: JsonRef<'_>, projected: Option<JsonRef<'_>>) -> bool {
    let constants = |map: Option<JsonRef<'_>>| {
        let mut constants = BTreeMap::new();
        for location in LOCATIONS {
            let slots = map.and_then(|m| m.get(location)).and_then(|l| l.members());
            for slot in slots.into_iter().flatten() {
                if let (Some(name), Some(value)) = (slot.name.as_str(), slot.value.get("const")) {
                    let name = if location == "header" {
                        name.to_ascii_lowercase()
                    } else {
                        name.to_owned()
                    };
                    constants.insert((location, name), value.to_owned());
                }
            }
        }
        constants
    };
    let (old, new) = (constants(Some(map)), constants(projected));
    old.len() != new.len()
        || old.iter().any(|(slot, value)| {
            new.get(slot)
                .is_none_or(|v| value.semantic_eq(v) != Some(true))
        })
}

/// The binding data the kind reads, without `x-` members and without the response
/// adaptation an author writes. The caller compares the merged `partMedia` separately.
/// An author's `media` is also left out.
fn meaningful(data: JsonRef<'_>, media: bool, response_media: bool) -> Result<JsonValue, Error> {
    let mut out = String::from("{");
    let mut first = true;
    for member in data.members().into_iter().flatten() {
        let Some(name) = member.name.as_str() else {
            continue;
        };
        if name.starts_with("x-")
            || matches!(name, "output" | "failure" | "partMedia")
            || (media && name == "media")
            || (response_media && name == "responseMedia")
        {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&text(name)?.0);
        out.push(':');
        out.push_str(member.value.text());
    }
    out.push('}');
    JsonValue::parse_with_limits(out, crate::admitted_json_limits()).map_err(|_| {
        Error::new(
            ErrorKind::Limit,
            "result-limit",
            crate::Remedy::implementation_limit("result_bytes"),
        )
    })
}
/// What pull would write, keeping the binding's response adaptation and `x-` members, and
/// its `media` in place of pull's when `media` is the author's, as JSON text.
fn with_authored(
    data: JsonRef<'_>,
    written: JsonRef<'_>,
    media: bool,
    response_media: bool,
    parts: &PartMedia<'_>,
) -> Result<String, Error> {
    let authored = data.members().into_iter().flatten().filter(|member| {
        member.name.as_str().is_some_and(|name| {
            name.starts_with("x-")
                || matches!(name, "output" | "failure")
                || response_media && name == "responseMedia"
        })
    });
    let own_media = data
        .members()
        .into_iter()
        .flatten()
        .find(|member| media && member.name.as_str() == Some("media"));
    let mut members = Vec::new();
    for member in written.members().into_iter().flatten() {
        match member.name.as_str() {
            Some("media") if media => {}
            Some("responseMedia") if response_media => {}
            Some("partMedia") => {}
            Some("method") => {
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
        out.push_str(&text(member.name.as_str().unwrap_or_default())?.0);
        out.push(':');
        out.push_str(member.value.text());
    }
    if !parts.is_empty() {
        out.push_str(",\"partMedia\":");
        part_media_data(parts).write(&mut out);
    }
    out.push('}');
    Ok(out)
}

type PartMedia<'a> = BTreeMap<&'a str, &'a str>;

fn part_entries(parts: Option<JsonRef<'_>>) -> impl Iterator<Item = (&str, &str)> {
    parts
        .and_then(|parts| parts.members())
        .into_iter()
        .flatten()
        .filter_map(|part| Some((part.name.as_str()?, part.value.as_str()?)))
}

/// For the request media the binding would send, keep matching authored choices and use
/// pull's choices for the remaining parts of the projected Media Type Object.
fn part_media_for_pull<'a>(
    data: &BindingData<'a>,
    projection: &'a Projection,
    profile: &analysis::Profile,
    media: Option<&str>,
) -> PartMedia<'a> {
    let Some(body) = &profile.body else {
        return BTreeMap::new();
    };
    let projected = projection
        .data
        .get("media")
        .and_then(|media| media.as_str());
    let mut parts = BTreeMap::new();
    if media == projected || media.is_some_and(|m| body.applies_chosen(m, projected)) {
        parts.extend(part_entries(projection.data.get("partMedia")));
    }
    parts.extend(
        part_entries(data.part_media)
            .filter(|(name, choice)| body.matches_part_media(media, name, choice)),
    );
    parts
}

fn part_media_data(parts: &PartMedia<'_>) -> J {
    J::Obj(
        parts
            .iter()
            .map(|(name, media)| ((*name).to_owned(), J::Str((*media).to_owned())))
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
    let original = body.projected(media);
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
            if profile.declares(from, name) {
                continue;
            }
            let mut destinations = LOCATIONS
                .into_iter()
                .filter(|to| profile.declares(to, name));
            let Some(to) = destinations.next() else {
                continue;
            };
            if destinations.next().is_some() || projected_slot(Some(map), to, name).is_some() {
                continue;
            }
            candidates
                .entry((to, slot_name(to, name)))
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
/// the declarations now need or reject it, and removed with the request body.
fn wire(
    raw: JsonRef<'_>,
    data: &BindingData<'_>,
    profile: &analysis::Profile,
    projection: &Projection,
    keep_response: bool,
    moves: &MovedSlots<'_>,
) -> Option<J> {
    let mut changed = false;
    let mut members: Vec<(String, J)> = Vec::new();
    let mut map_written = None;
    if let Some(map) = data.input {
        let mut locations: Vec<(String, J)> = Vec::new();
        for member in map.members().into_iter().flatten() {
            let location = member.name.as_str().unwrap_or_default().to_owned();
            if location == "body" {
                if profile.body.is_none() {
                    changed = true;
                } else {
                    locations.push((location, J::Raw(member.value.text().to_owned())));
                }
                continue;
            }
            let mut slots = Vec::new();
            let mut moved = false;
            for slot in member.value.members().into_iter().flatten() {
                let name = slot.name.as_str().unwrap_or_default();
                if profile.declares(&location, name) {
                    slots.push((name.to_owned(), J::Raw(slot.value.text().to_owned())));
                } else {
                    changed = true;
                    moved |= LOCATIONS
                        .iter()
                        .any(|to| moves.contains_key(&(*to, slot_name(to, name))));
                }
            }
            if !moved || !slots.is_empty() {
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
                let moved = moves.get(&(location, slot_name(location, name)));
                if moved.is_none() && !requires(profile, location, name) {
                    continue;
                }
                if projected_slot(Some(map), location, name).is_some() {
                    continue;
                }
                changed = true;
                let value = J::Raw(moved.copied().unwrap_or(slot.value).text().to_owned());
                match locations.iter_mut().find(|(l, _)| l == location) {
                    Some((_, J::Obj(slots))) => slots.push((name.to_owned(), value)),
                    _ => locations
                        .push((location.to_owned(), J::Obj(vec![(name.to_owned(), value)]))),
                }
            }
        }
        if profile.body_required && map.get("body").is_none() {
            changed = true;
            locations.push(("body".into(), J::Str(PAYLOAD_MEMBER.into())));
        }
        map_written = Some(J::Obj(locations));
    }
    // Content may be sent when the target declares a body and the binding can supply one.
    let content = profile.body.is_some()
        && data
            .input
            .is_none_or(|map| map.get("body").is_some() || profile.body_required);
    let projected_media = projection.data.get("media").and_then(|m| m.as_str());
    // A `media` no declared key matches makes the binding unusable, so it goes, with the
    // request body or alone; where content can still be sent, pull's own choice replaces it.
    let media = match (data.media, &profile.body) {
        (Some(_), None) => {
            changed = true;
            None
        }
        (Some(media), Some(body)) if !body.matches(media) => {
            changed = true;
            projected_media.filter(|_| content)
        }
        (None, Some(_)) if content && projected_media.is_some() => {
            changed = true;
            projected_media
        }
        (media, _) => media,
    };
    let formats = crate::formats::proposed(profile, media, Some(data), &mut Vec::new());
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
    if !keep_response {
        let selected = projection.data.get("responseMedia");
        changed |= data.response_media.is_some() || selected.is_some();
        if let Some(selected) = selected {
            members.push(("responseMedia".into(), J::Raw(selected.text().to_owned())));
        }
    }
    if !changed {
        return None;
    }
    for member in raw.members().into_iter().flatten() {
        let Some(name) = member.name.as_str() else {
            continue;
        };
        match name {
            "media" => {}
            "arrayFormat" => {}
            "partMedia" if content => {}
            "responseMedia" if !keep_response => {}
            "input" => {
                if let Some(map) = &map_written {
                    members.push(("input".into(), map.clone()));
                }
            }
            "path" | "method" => {
                members.push((name.to_owned(), J::Raw(member.value.text().to_owned())));
                if name == "method"
                    && let Some(media) = media
                {
                    members.push(("media".into(), J::Str(media.to_owned())));
                }
            }
            _ => members.push((name.to_owned(), J::Raw(member.value.text().to_owned()))),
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
            Message::from("Reading the proposed binding data reached ")
                .fixed(setting)
                .fixed(" (maximum ")
                .value(maximum)
                .fixed(unit)
                .fixed(")."),
            Remedy::implementation("admission of larger binding data"),
        )
    })?;
    let data = match BindingData::read(value.view()) {
        Ok(data) => data,
        Err(unacted) => {
            let crate::stop::Stop::Refused(refusal) =
                crate::invocation::unacted_refusal(value.view(), unacted)
            else {
                unreachable!("binding admission yields a refusal");
            };
            return Err((
                Message::default().value(refusal.sentence()),
                refusal.remedy().clone().stated(),
            ));
        }
    };
    if let Some((_, cause, remedy)) = data.unusable_because(profile) {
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

/// Resource evidence uses the inventory limitation's shape on every report row.
fn resource_details(needs: &crate::needs::Needs) -> BTreeMap<&'static str, Json> {
    if needs.resources.is_empty() {
        BTreeMap::new()
    } else {
        BTreeMap::from([(
            "inventory",
            Json::serde(&serde_json_compat::json!({
                "requiredResources": needs.resources
            })),
        )])
    }
}

// Limit the entire search as well as individual comparisons. After the work
// has been spent, unproved candidates stay possible and cannot establish a pair.
const MIN_RENAME_WORK: usize = 16_384;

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
        self.direct.target(from)
    }

    fn direct_names(&self, from: &str, to: &str) -> bool {
        self.direct.mentions(from, to)
    }

    fn can_compare(&self, left: usize, right: usize) -> bool {
        left.saturating_mul(right).saturating_mul(MIN_RENAME_WORK) <= self.proof_budget.get()
    }

    fn compare_named(&self, from: &str, to: &str) -> Result<Verdict, Error> {
        let pair = (from.to_owned(), to.to_owned());
        if let Some(&verdict) = self.named_proofs.borrow().get(&pair) {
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
            self.named_proofs.borrow_mut().insert(pair, verdict);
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
        if work > self.proof_budget.get() {
            return Ok(Verdict::Unassessed);
        }
        through::charge(&self.proof_budget, work)?;
        let mut limits = ComparisonLimits::default();
        limits.max_work = Some(work);
        let targets = names.values().cloned().collect();
        let names = names
            .iter()
            .map(|(from, to)| Ok((from.clone(), text(&format!("#/schemas/{to}"))?.0)))
            .collect::<Result<_, Error>>()?;
        let scratch = std::cell::Cell::new(work);
        let value = renames::named(left, &names, &scratch, self.control)?
            .unwrap_or_else(|| left.to_owned());
        let held = self.original.schema(right.to_owned());
        self.compare_rewritten(&value, &held, &targets, &limits)
            .map(|(verdict, _)| verdict)
    }
}

/// Why the report is not exhaustive, naming the resources that would establish more.
fn limitation(prepared: &analysis::Prepared, missing: &BTreeSet<String>) -> Result<Json, Error> {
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
    let message = if prepared.exhaustive {
        "The source references files that were not supplied (OA31-016)."
    } else {
        INVENTORY
    };
    let remedy = resources.first().map_or_else(
        || Remedy::description("/paths"),
        |uri| Remedy::resource(crate::needs::without_userinfo(uri)),
    );
    Ok(Json::serde(&serde_json_compat::json!({
        "code": crate::qualified("inventory-incomplete"),
        "message": String::from(remedy.render(message.into())),
        "details": {"inventory": {"requiredResources": resources}, "remedy": remedy.details()}
    })))
}
fn parameter_remedy(unit: &analysis::Unit, parameter: &projection::Dropped) -> Remedy {
    let pointer = unit
        .operation
        .describe()
        .ok()
        .and_then(|description| {
            description
                .parameters
                .iter()
                .find(|p| {
                    use dynamic_openapi_client::ParameterLocation::*;
                    p.name() == parameter.name
                        && matches!(
                            (p.location(), parameter.location),
                            (Path, "path")
                                | (Query, "query")
                                | (Header, "header")
                                | (Cookie, "cookie")
                        )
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
    Remedy::description(pointer)
}

fn cookie_remedy(context: &str) -> Remedy {
    if context == projection::COOKIE_API_KEY {
        Remedy::context("/credentials")
    } else {
        Remedy::description("/components/securitySchemes")
    }
}

fn scheme_pointer(unit: &analysis::Unit) -> String {
    unit.operation
        .describe()
        .ok()
        .and_then(|description| {
            analysis::undefined_scheme_pointer(&description).or_else(|| {
                description.security.iter().find_map(|alternative| {
                    alternative
                        .authored
                        .members()
                        .into_iter()
                        .flatten()
                        .next()
                        .map(|(name, _)| {
                            format!(
                                "/components/securitySchemes/{}",
                                crate::request::pointer_token(name)
                            )
                        })
                })
            })
        })
        .unwrap_or_else(|| "/components/securitySchemes".into())
}

fn projection_notice_remedy(unit: &analysis::Unit, code: &str, caller_base_url: bool) -> Remedy {
    match code {
        "response-media-chosen" => Remedy::binding_data("/responseMedia").stated(),
        "relative-server-url" if caller_base_url => Remedy::context("/server/baseUrl"),
        "relative-server-url" => Remedy::description("/servers"),
        "paths-key-components" | "path-template-shared" => Remedy::description("/paths"),
        "content-key-ignored" => Remedy::description(unit.source_ref.clone()),
        "response-key-ignored" => Remedy::description(format!("{}/responses", unit.source_ref)),
        "text-body-type" => Remedy::description(format!("{}/requestBody/content", unit.source_ref)),
        "parameter-bound-as-constant" => Remedy::binding_data("/input"),
        _ => unreachable!("projection notes have a designated remedy"),
    }
}

fn input_notice(
    note: &projection::InputNote,
    data: JsonRef<'_>,
    field: &'static str,
) -> Result<Json, Error> {
    if note.code == "deep-object-reading" {
        let mut entry = BTreeMap::from([
            (field, text(&crate::qualified(note.code))?),
            ("message", text(&note.message)?),
        ]);
        if let Some(pointer) = input_pointer(note, data) {
            entry.insert(
                "details",
                object(BTreeMap::from([("inputPointer", text(&pointer)?)]))?,
            );
        }
        return object(entry);
    }
    let pointer = input_pointer(note, data);
    let remedy = match note.code {
        "form-part-media-required" => Remedy::binding_data(format!(
            "/partMedia/{}",
            crate::request::pointer_token(&note.name)
        ))
        .stated(),
        "parameter-supplied-or-ignored" | "deep-object-reading" | "parameter-credential" => {
            Remedy::binding_data("/input")
        }
        "form-member-not-sendable" => {
            Remedy::implementation("the declared form member's serialization")
        }
        "style-member-not-sendable" | "cookie-collection-not-sendable" => {
            pointer.as_ref().map_or_else(
                || Remedy::binding_data("/input"),
                |at| Remedy::input(at.clone()),
            )
        }
        _ => unreachable!("input notes have a designated remedy"),
    };
    let mut details = BTreeMap::from([("remedy", Json::serde(&remedy.details()))]);
    if let Some(pointer) = pointer {
        details.insert("inputPointer", text(&pointer)?);
    }
    object(BTreeMap::from([
        (field, text(&crate::qualified(note.code))?),
        ("message", remedy_message(&note.message, &remedy)?),
        ("details", object(details)?),
    ]))
}

fn input_pointer(note: &projection::InputNote, data: JsonRef<'_>) -> Option<String> {
    use crate::request::pointer_token;
    let body = note.location == "body";
    let mut pointer = if let Some(map) = data.get("input") {
        let slots = map.get(note.location)?;
        let slot = if body { slots } else { slots.get(&note.name)? };
        match Slot::read(slot, body)? {
            Slot::Member(member) => format!("/{}", pointer_token(member)),
            Slot::Const(_) => return None,
            Slot::Rest => {
                // A residual body cannot take a member already mapped to a parameter.
                if LOCATIONS
                    .iter()
                    .filter_map(|loc| map.get(loc))
                    .flat_map(|slots| slots.members().into_iter().flatten())
                    .any(|slot| slot.value.as_str() == Some(note.name.as_str()))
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

fn unmatched(
    reason: &str,
    message: &str,
    remedy: Remedy,
) -> Result<BTreeMap<&'static str, Json>, Error> {
    labelled("unmatched", reason, message, remedy)
}
fn judged_parts_current(
    message: &str,
    remedy: Remedy,
) -> Result<BTreeMap<&'static str, Json>, Error> {
    let mut entry = unassessed(ONLY_UNJUDGED_MEMBERS, message, remedy)?;
    entry.insert("judgedPartsCurrent", Json::boolean(true));
    Ok(entry)
}
fn unassessed(
    reason: &str,
    message: &str,
    remedy: Remedy,
) -> Result<BTreeMap<&'static str, Json>, Error> {
    labelled("unassessed", reason, message, remedy)
}
fn labelled(
    status: &str,
    reason: &str,
    message: &str,
    remedy: Remedy,
) -> Result<BTreeMap<&'static str, Json>, Error> {
    Ok(BTreeMap::from([
        ("status", text(status)?),
        ("reasonCode", text(&crate::qualified(reason))?),
        ("message", remedy_message(message, &remedy)?),
        ("details", remedy_details(&remedy)?),
    ]))
}
fn remedy_message(cause: &str, remedy: &Remedy) -> Result<Json, Error> {
    text(&remedy.render(Message::default().value(cause)))
}

fn remedy_details(remedy: &Remedy) -> Result<Json, Error> {
    object(BTreeMap::from([("remedy", Json::serde(&remedy.details()))]))
}

fn limit<E>(_: E) -> Error {
    Error::new(
        ErrorKind::Limit,
        "result-limit",
        crate::Remedy::implementation_limit("result_bytes"),
    )
}

/// The exact JSON text of one part of a pull result. Parts are encoded once and composed
/// by copying text, so the result is parsed once, when the pull finishes; composing
/// [`JsonValue`]s would re-parse every nested part at each level.
#[derive(Clone)]
struct Json(String);
impl Json {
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
            serde_json_compat::from_str::<serde_json_compat::Value>(result.value().value().text())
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
        let report = JsonValue::parse(result.value().value().text())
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
                false,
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
            serde_json_compat::from_str::<serde_json_compat::Value>(result.value().value().text())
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
            serde_json_compat::from_str::<serde_json_compat::Value>(result.value().value().text())
                .unwrap();
        let existing = report["report"]["existing"].as_array().unwrap();
        assert_eq!(existing.len(), BINDINGS / 2);
        assert!(existing.iter().all(|e| e["status"] == "current"));
        // Bindings giving the operation the same input are compared once.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 1);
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
            serde_json_compat::from_str::<serde_json_compat::Value>(result.value().value().text())
                .unwrap();
        let existing = report["report"]["existing"].as_array().unwrap();
        assert_eq!(existing.len(), BINDINGS);
        assert!(existing.iter().all(|entry| entry["status"] == "stale"));
        // Every binding realizes the same operation at the same target: one comparison of
        // its input; its output is declared on neither side.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 1);
    }
}
