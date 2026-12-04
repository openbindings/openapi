//! Source pull: what one source of either kind offers, as additions and a report against
//! the original document.
//!
//! Each target this implementation can represent is offered as a natural operation (see
//! [`crate::projection`]), a binding under `<operationKey>.<sourceKey>` whose member map
//! runs it with no evaluator, and the schemas they refer to. Existing bindings of the source
//! are matched to targets by their `{path, method}` data, never by position, and judged side
//! by side: a side pull would write is current or stale. An author's member map is judged
//! through itself ([`through`]): pull proposes for it what the wire now requires, and the
//! operation input that map gives the target now.
mod renames;
mod through;

use crate::{
    Error, ErrorKind, OpenApi, analysis,
    binding::{BindingData, Unacted},
    check,
    projection::{self, J, LOCATIONS, Projection, Projector, Relocated},
};
use openbindings::{ConformantDocument, JsonKind, JsonRef, JsonValue, WorkControl};
use openbindings_schema_comparison::{
    ComparisonContext, ComparisonLimits, ReferenceContext, SchemaInput,
    identical_with_references_and_control,
};
use openbindings_source_pull::{
    CancellationToken, PullFailure, PullOutcome, PullRequest, PullResult, SourcePuller,
};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    future::{Ready, ready},
};

const PROFILE_UNSUPPORTED: &str =
    "This implementation cannot faithfully represent the declared operation profile.";
/// The reason a target is excluded when its request body declares only `multipart/*` types
/// other than `multipart/form-data`, which the kinds exclude (OA31-132).
pub(crate) const MEDIA_EXCLUDED: &str = "request-media-excluded";
/// The reason a target is not offered when its required request body declares a key that is
/// not a media type, carries `boundary`, holds CR or LF or repeats another, which makes the
/// body unusable (OA31-035).
pub(crate) const MEDIA_UNUSABLE: &str = "request-media-unusable";
/// The reason a target is not offered when its required request body is a form whose
/// member has a property schema of another dialect than OAS's own or JSON Schema 2020-12,
/// which makes the body unusable (OA31-079).
pub(crate) const BODY_DIALECT: &str = "request-body-dialect-unusable";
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
const EXCLUSIONS: [(&str, &str, &str); 26] = [
    (MEDIA_EXCLUDED, "OA31-073", MEDIA_EXCLUDED_MESSAGE),
    (
        "security-scheme-excluded",
        "OA31-098",
        "Every security alternative names an http scheme other than basic or bearer, which the kind excludes.",
    ),
    ("security-header-unusable", "OA31-098", SECURITY_UNUSABLE),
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
        "The Paths key holds text the URL parser would change or reject, so no target URL built from it can be sent (OA31-091, OA31-093).",
    ),
    (
        "path-dot-segment-unusable",
        "OA31-027",
        "The Paths key holds a dot segment or a backslash, which the URL parser would change, so its targets are unusable (OA31-027).",
    ),
    (
        "path-template-ambiguous",
        "OA31-027",
        "Another Paths key equals this one once template names are disregarded, so both are unusable (OA31-027).",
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
        "A header parameter names a field the kind owns, or a required one names a field a header parameter cannot be sent as, or is not a token, so the target is unusable (OA31-071, OA31-104, OA31-108).",
    ),
    (
        "cookie-array-unusable",
        "OA31-072",
        "A required array cookie parameter cannot be sent as a single cookie pair (OA31-072).",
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
        analysis::DECLARATION_UNUSABLE,
        "OA31-023",
        "An effective parameter's declaration is malformed, lacks a field, or holds a reference that does not resolve, which makes the target unusable (OA31-023).",
    ),
    (
        FORM_CONTENT_TYPE,
        "OA31-078",
        "An Encoding Object of the required request body's form gives a contentType the kind does not admit, which makes the body unusable (OA31-078).",
    ),
    (
        FORM_HEADER,
        "OA31-083",
        "An Encoding Object of the required multipart body requires a part header other than Content-Type, which nothing supplies, so the body is unusable (OA31-083).",
    ),
    (
        FORM_PART,
        "OA31-084",
        "A member the required multipart body requires declares a content coding, so its part, and the body, cannot be sent (OA31-084).",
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
const KEY_UNRESOLVED: &str = "No generated operation key is unique for this target; the target is not declared invalid or excluded by a kind rule";
const COMPARISON: &str =
    "The operation's schemas could not be compared with what the source offers.";
const CONFLICT: &str =
    "The document already identifies an operation by this key, with other schemas.";
const SCHEMA_CONFLICT: &str =
    "The operation needs a schema the document already holds under this key with another shape.";
const STALE: &str = "The binding or its operation differs from what the source now describes.";
/// What a report says of an author's member map naming a slot pull does not project.
const NOT_ASSESSED: &str = "The binding's member map names a slot this implementation does not project, so it does not judge the operation's input.";
const INPUT_NOT_PROJECTED: &str = "The operation's input differs from what this implementation projects, which does not carry every source constraint.";
const OUTPUT_NOT_PROJECTED: &str = "The operation's output differs from what this implementation projects, which does not carry every source constraint.";
const FAILURE: &str = "The binding maps other responses to values with failure, which this implementation does not project, so it does not judge the operation's output.";
const INVENTORY: &str = "The supplied resources and implemented interaction profile do not establish every source unit; no empty/full inventory claim is made";
const WEBHOOK: &str =
    "A webhook describes requests the API makes, which are not targets of the kind.";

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
                        ..Error::new(ErrorKind::InvalidInput, "key-prefix-invalid")
                    })
            })
            .transpose()?
            .unwrap_or_default();
        let interface = request.interface();
        let source = interface
            .source(request.source())
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing-source"))?;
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
            projections.push(match &unit.profile {
                Ok(profile) => {
                    let projection = projector.project(unit, profile)?;
                    #[cfg(test)]
                    self.projections
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Some(projection)
                }
                Err(_) => None,
            });
        }
        let relocated = std::mem::take(&mut projector.relocated);
        drop(projector);
        drop(relay);
        let mut pull = Pull::new(
            request,
            key_prefix,
            &prepared,
            control,
            self.options.result_bytes,
            projections,
            relocated,
        )?;
        let bound = pull.account_existing()?;
        for index in 0..prepared.units.len() {
            check(control)?;
            if !bound.contains(&index) {
                pull.offer(index)?;
            }
            pull.unsent_parameters(index)?;
        }
        #[cfg(test)]
        self.comparisons
            .fetch_add(pull.compared.get(), std::sync::atomic::Ordering::Relaxed);
        pull.finish(self.options.result_bytes)
    }
}

/// A comparison's verdict, with the relocated keys it kept as leaves ([`Pull::compare`]).
type Judged = (Verdict, BTreeSet<String>);
struct RenamedSide {
    value: JsonValue,
    verdict: Verdict,
    leaves: BTreeSet<String>,
    pairs: BTreeSet<renames::Pair>,
}
/// A classification's operation key, new input text and members not compared
/// ([`Pull::classify`]).
type Classified = (String, String, Vec<String>);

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
    NonBreaking,
    Dangerous,
    Breaking,
}
impl Change {
    fn label(self) -> &'static str {
        match self {
            Self::NonBreaking => "non-breaking",
            Self::Dangerous => "dangerous",
            Self::Breaking => "breaking",
        }
    }
}

/// What one existing binding of the pulled source binds.
enum Bound {
    /// Its data is not this kind's target form.
    Unrecognized,
    /// A target form naming no operation the source enumerates.
    Absent,
    /// Data naming a target that is not valid under the kind.
    Invalid(usize),
    /// A target with a JSONata expression, which this implementation does not evaluate.
    Adapted(usize),
    /// Data this implementation can act on, for this target.
    Target(usize),
}
impl Bound {
    /// The enumerated target the binding binds, if any.
    fn target(&self) -> Option<usize> {
        match self {
            Self::Unrecognized | Self::Absent => None,
            Self::Invalid(index) | Self::Adapted(index) | Self::Target(index) => Some(*index),
        }
    }
}

/// What a pull proposes for one existing binding, side by side.
#[derive(Default)]
struct Proposal {
    /// The proposed binding data, as JSON text.
    data: Option<String>,
    input: Option<String>,
    output: Option<String>,
    remove_output: bool,
    change: Option<Change>,
    /// What could not be judged, each part once with its reason and what the report says,
    /// in the order found: the first reason labels an unassessed entry, and a stale entry's
    /// message names every part.
    unjudged: Vec<(&'static str, String)>,
}
impl Proposal {
    fn change(&mut self, change: Change) {
        self.change = Some(self.change.map_or(change, |c| c.max(change)));
    }
    fn unassessed(&mut self, reason: &'static str, message: impl Into<String>) {
        let message = message.into();
        if !self.unjudged.iter().any(|(_, said)| *said == message) {
            self.unjudged.push((reason, message));
        }
    }
    /// What the report says beside `first`: each part left unjudged.
    fn said(&self, first: &str) -> String {
        let mut said = first.to_owned();
        for (_, message) in &self.unjudged {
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
    /// The binding's media applies a declared key other than the one pull projects the body
    /// under, so pull has no schema for the body it sends.
    Media,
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
    /// schema at each member left unjudged it declares, as JSON text and value, with the
    /// relocated keys the parts pull writes refer to.
    Differs(String, JsonValue, BTreeSet<String>),
    /// Nothing can be judged around them: the schemas are not objects whose members can be
    /// told apart, or the comparison could not finish.
    Unjudged(BTreeSet<String>),
    /// The judged parts would need a name correspondence the references cannot establish.
    Ambiguous(BTreeSet<String>),
}

/// What a report says of each member a side leaves unjudged, grouped by why.
fn unjudged_notes(unjudged: &BTreeMap<String, Why>, output: bool) -> Vec<(&'static str, String)> {
    let side = if output { "output" } else { "input" };
    let mut notes = Vec::new();
    for why in [Why::Lossy, Why::Media, Why::Unsent] {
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
        notes.push(match why {
            Why::Lossy => (
                "schema-contract-not-projected",
                format!(
                    "This implementation does not carry every source constraint of the operation's {side} {members}, so it leaves {them} unjudged."
                ),
            ),
            Why::Media => (
                "input-map-not-assessed",
                format!(
                    "The binding's media applies a declared key other than the one this implementation projects the body under, so it leaves the operation's input {members} unjudged."
                ),
            ),
            Why::Unsent => (
                "input-map-not-assessed",
                format!(
                    "This implementation does not project the optional request body, which it cannot send under its declared media, so it leaves the operation's input {members} unjudged."
                ),
            ),
        });
    }
    notes
}

struct Pull<'a> {
    interface: &'a ConformantDocument,
    source: &'a str,
    key_prefix: &'a str,
    prepared: &'a analysis::Prepared,
    control: &'a dyn WorkControl,
    /// Each target's projection, by its position; `None` for an unsupported target.
    projections: Vec<Option<Result<Projection, &'static str>>>,
    relocated: BTreeMap<String, Relocated>,
    /// The original document, against which its schemas' references resolve.
    original: ComparisonContext,
    /// Every offered input, output and relocated schema, in one document their references
    /// resolve in.
    offered: JsonValue,
    offered_context: ComparisonContext,
    operations: BTreeMap<String, Json>,
    bindings: BTreeMap<String, Json>,
    added: Vec<Json>,
    existing: Vec<Json>,
    omitted: Vec<Json>,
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
    /// The change a new input makes for an existing operation's callers, by the operation's
    /// key, the new input's text and the members not compared, so bindings sharing all three
    /// classify it once.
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
    /// Schema comparisons made.
    #[cfg(test)]
    compared: std::cell::Cell<usize>,
}
impl<'a> Pull<'a> {
    fn new(
        request: &'a PullRequest,
        key_prefix: &'a str,
        prepared: &'a analysis::Prepared,
        control: &'a dyn WorkControl,
        report: usize,
        projections: Vec<Option<Result<Projection, &'static str>>>,
        relocated: BTreeMap<String, Relocated>,
    ) -> Result<Self, Error> {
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
        let offered = JsonValue::parse_with_limits(text.as_bytes(), unbounded)
            .map_err(|_| Error::new(ErrorKind::Limit, "pull-result-limit"))?;
        let interface = request.interface();
        Ok(Self {
            interface,
            source: request.source(),
            key_prefix,
            prepared,
            control,
            projections,
            relocated,
            original: ComparisonContext::new(interface.document().value().clone()),
            offered_context: ComparisonContext::new(offered.clone()),
            offered,
            operations: BTreeMap::new(),
            bindings: BTreeMap::new(),
            added: Vec::new(),
            existing: Vec::new(),
            omitted: Vec::new(),
            report,
            sides: std::cell::Cell::new(report),
            judged: RefCell::default(),
            mapped: RefCell::default(),
            classified: RefCell::default(),
            schema_verdicts: RefCell::default(),
            reached: BTreeSet::new(),
            needed: BTreeSet::new(),
            correspondences: RefCell::default(),
            active_renames: RefCell::default(),
            #[cfg(test)]
            compared: Default::default(),
        })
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
        self.compare_accounting(offered, existing, &BTreeSet::new())
    }

    fn compare_accounting(
        &self,
        offered: Option<&SchemaInput>,
        existing: Option<&SchemaInput>,
        renamed: &BTreeSet<String>,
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
        let limits = ComparisonLimits::default();
        let verdict = match identical_with_references_and_control(
            offered,
            existing,
            &accounted,
            &limits,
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
        renames::align(
            offered,
            held,
            &|key| self.relocated.contains_key(key),
            &|key| self.has_schema(key),
            self.control,
        )
    }

    fn observe_refs(&self, alignment: &renames::Alignment<'_>) {
        let mut observed = self.correspondences.borrow_mut();
        for pair in &alignment.pairs {
            observed.insert(pair);
        }
        observed.uncertain(alignment);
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
        let input = self.offered_context.schema(value.clone());
        let (verdict, mut leaves) = self.compare_accounting(Some(&input), Some(held), &targets);
        // These leaves are accounted for by their pairs, not by the source's key.
        leaves.retain(|key| !targets.contains(key));
        Ok(Some(RenamedSide {
            value,
            verdict,
            leaves,
            pairs,
        }))
    }
    /// How an existing operation's slot compares with target `index`'s offer, once per
    /// operation, target and slot, with the relocated keys the comparison relies on.
    fn judge_slot(
        &self,
        operation: &openbindings::Operation,
        index: usize,
        output: bool,
    ) -> Judged {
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
                Bound::Target(index) => self.judge(&binding, index)?,
            };
            entry.insert("binding", text(binding.key())?);
            let entry = object(entry)?;
            self.charge(&entry)?;
            self.existing.push(entry);
        }
        Ok(bound)
    }

    fn bound(&self, binding: &openbindings::Binding) -> Bound {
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
        match BindingData::read(data.view()) {
            Err(Unacted::Invalid(_)) => Bound::Invalid(index),
            Err(Unacted::Expression) => Bound::Adapted(index),
            Ok(_) => Bound::Target(index),
        }
    }

    /// Judge one existing binding of target `index`, side by side.
    fn judge(
        &mut self,
        binding: &openbindings::Binding,
        index: usize,
    ) -> Result<BTreeMap<&'static str, Json>, Error> {
        let unit = &self.prepared.units[index];
        let profile = match &unit.profile {
            Ok(profile) => profile,
            Err(reason) => return unassessed(reason, &self.explained(unit, reason)?),
        };
        let projection = match &self.projections[index] {
            Some(Ok(projection)) => projection,
            Some(Err(reason)) => return unassessed(reason, &self.explained(unit, reason)?),
            None => return unassessed("profile-unsupported", PROFILE_UNSUPPORTED),
        };
        // `bound` read this data as a target form this implementation acts on.
        let invalid = || {
            unassessed(
                "binding-data-invalid",
                "The binding's data is not valid under the kind.",
            )
        };
        let Some(raw) = binding.data() else {
            return invalid();
        };
        let Ok(data) = BindingData::read(raw.view()) else {
            return invalid();
        };
        let operation = binding.operation();
        let mut proposal = Proposal::default();
        // A `media` applying the declared key pull's projection sends the body under is an
        // author's spelling of pull's own choice, valid under OA31-033, and kept as written.
        // One applying another key sends a body pull did not project, so the input side is
        // then the author's.
        let chosen = projection.data.get("media").and_then(|m| m.as_str());
        let (authored_media, other_key) = match (data.media, &profile.body) {
            (Some(media), Some(body)) if body.applies_chosen(media, chosen) => (true, false),
            (Some(media), Some(body)) => (false, body.matches(media)),
            _ => (false, false),
        };
        // The input side is pull's when its member map is one pull writes.
        let written = data
            .input
            .filter(|map| generated_map(*map, projection, profile));
        let generated = written.filter(|_| !other_key);
        if let Some(map) = generated {
            let current = if authored_media {
                meaningful(raw.view(), true)?
                    .semantic_eq(&meaningful(projection.data.view(), true)?)
            } else {
                meaningful(raw.view(), false)?.semantic_eq(&projection.data)
            } == Some(true);
            if !current {
                proposal.data = Some(with_authored(
                    raw.view(),
                    projection.data.view(),
                    authored_media,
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
                    .ok_or_else(|| Error::new(ErrorKind::Limit, "result-limit"))?
                    .to_owned(),
                unjudged: projection
                    .lossy_members
                    .iter()
                    .map(|member| (member.clone(), Why::Lossy))
                    .collect(),
                whole: false,
            };
            let (reached, needed) =
                self.judge_side(&operation, false, &side, judged, &mut proposal)?;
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
            let repaired = match wire(raw.view(), &data, profile, projection).map(|f| f.text()) {
                // A repair is proposed only when a call would admit the binding it leaves.
                Some(fixed) if !usable(&fixed, profile) => {
                    proposal.unassessed(
                        "binding-repair-unavailable",
                        "The binding no longer fits the target, and this implementation has no repair of its authored member map that a call would admit.",
                    );
                    None
                }
                Some(fixed) => {
                    proposal.change(Change::Breaking);
                    let value = JsonValue::parse(fixed.as_bytes())
                        .map_err(|_| Error::new(ErrorKind::Limit, "result-limit"))?;
                    proposal.data = Some(fixed);
                    Some(Some(value))
                }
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
                    ),
                    Some(map) => {
                        let side = through::input(
                            map,
                            projection,
                            profile,
                            &self.offered,
                            index,
                            other_key,
                            &self.sides,
                        )?;
                        match side {
                            Ok(side) => {
                                let judged = self.judge_mapped(&operation, &side, false);
                                let (reached, needed) =
                                    self.judge_side(&operation, false, &side, judged, &mut proposal)?;
                                if needed {
                                    self.needed.extend(reached.iter().cloned());
                                }
                                self.reached.extend(reached);
                            }
                            Err(message) => {
                                proposal.unassessed("input-map-not-assessed", message)
                            }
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
        let offered = projection.output.is_some();
        let existing = operation.output().is_some();
        if let Some(map) = &data.output {
            let side = through::output(map, projection, &self.offered, index, &self.sides)?;
            match side {
                Ok(side) if failure => {
                    let (verdict, leaves) = self.judge_mapped(&operation, &side, true);
                    if verdict != Verdict::Same {
                        proposal.unassessed("output-adapted", FAILURE);
                    }
                    self.reached.extend(leaves);
                }
                Ok(side) => {
                    let judged = self.judge_mapped(&operation, &side, true);
                    let (reached, needed) =
                        self.judge_side(&operation, true, &side, judged, &mut proposal)?;
                    if needed {
                        self.needed.extend(reached.iter().cloned());
                    }
                    self.reached.extend(reached);
                }
                Err(message) => proposal.unassessed("output-adapted", message),
            }
        } else if failure {
            if self.judge_slot(&operation, index, true).0 != Verdict::Same {
                proposal.unassessed("output-adapted", FAILURE);
            }
        } else {
            match (existing, offered) {
                (false, false) => {}
                (false, true) => {
                    proposal.output = projection.output.clone();
                    proposal.change(Change::NonBreaking);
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
                        let uri = serde_json_compat::to_string(uri).unwrap_or_default();
                        return unassessed(
                            ONLY_UNJUDGED_MEMBERS,
                            &format!(
                                "The whole output refers to {uri}. Pull can see changes to the reference or the response around it. It cannot see changes inside the external file."
                            ),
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
                    let (reached, needed) =
                        self.judge_side(&operation, true, &side, judged, &mut proposal)?;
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
        let Some(change) = proposal.change else {
            // A binding passes the row 64 check only if every unassessed side was
            // successfully compared around the members pull cannot judge.
            let decisive = proposal
                .unjudged
                .iter()
                .find(|(reason, _)| *reason != ONLY_UNJUDGED_MEMBERS)
                .or_else(|| proposal.unjudged.first());
            return match decisive {
                Some((ONLY_UNJUDGED_MEMBERS, _)) => unassessed(
                    ONLY_UNJUDGED_MEMBERS,
                    &proposal.said("Pull found no difference outside the unjudged members."),
                ),
                Some((reason, message)) => unassessed(reason, &proposal.said(message)),
                None => Ok(BTreeMap::from([("status", text("current")?)])),
            };
        };
        let message = proposal.said(&stale_said(raw.view(), &operation, &proposal));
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
    ) -> Result<(BTreeSet<String>, bool), Error> {
        // A member pull has no schema for is never judged, even where it compares equal.
        let unseen = side.unjudged.values().any(|why| *why != Why::Lossy);
        let mut renamed_value = None;
        let mut renamed_targets = BTreeSet::new();
        if !side.whole
            && side.unjudged.is_empty()
            && let Some(held) = self.existing_slot(operation, output)
        {
            let alignment = self.align_refs(side.value.view(), held.schema().view())?;
            self.observe_refs(&alignment);
            if verdict != Verdict::Same {
                if alignment.ambiguous() {
                    proposal.unassessed(renames::AMBIGUOUS, renames::AMBIGUITY);
                    return Ok((leaves, false));
                }
                if let Some(renamed) = self.compare_renamed(&side.value, &held, alignment)? {
                    if renamed.verdict == Verdict::Unassessed {
                        proposal.unassessed("comparison-unavailable", COMPARISON);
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
        match verdict {
            Verdict::Same if !unseen => return Ok((leaves, false)),
            Verdict::Unassessed if side.whole || side.unjudged.is_empty() => {
                proposal.unassessed("comparison-unavailable", COMPARISON);
                return Ok((leaves, false));
            }
            _ => {}
        }
        let anew = proposal.data.is_some() && !output;
        let around = if side.whole {
            Some(Around::Unjudged(BTreeSet::new()))
        } else if side.unjudged.is_empty() {
            None
        } else {
            Some(self.around(operation, output, side)?)
        };
        let notes = unjudged_notes(&side.unjudged, output);
        let (text, value, refs) = match around {
            None => {
                let value = renamed_value.unwrap_or_else(|| side.value.clone());
                let mut refs = through::refs(value.view(), &self.relocated);
                refs.retain(|key| !renamed_targets.contains(key));
                (value.text().to_owned(), value, refs)
            }
            Some(Around::Agrees(kept)) => {
                for (_, message) in notes {
                    proposal.unassessed(ONLY_UNJUDGED_MEMBERS, message);
                }
                return Ok((kept, false));
            }
            Some(Around::Ambiguous(kept)) => {
                proposal.unassessed(renames::AMBIGUOUS, renames::AMBIGUITY);
                return Ok((kept, false));
            }
            Some(Around::Unjudged(kept)) if !anew => {
                if !notes.is_empty() {
                    proposal.unassessed(
                        "comparison-around-members-unavailable",
                        "Pull could not compare the schemas around the unjudged members.",
                    );
                } else {
                    let message = if output {
                        OUTPUT_NOT_PROJECTED
                    } else {
                        INPUT_NOT_PROJECTED
                    };
                    proposal.unassessed("schema-contract-not-projected", message);
                }
                for (reason, message) in notes {
                    proposal.unassessed(reason, message);
                }
                return Ok((leaves.into_iter().chain(kept).collect(), false));
            }
            Some(Around::Unjudged(_)) => (
                side.text.to_string(),
                side.value.clone(),
                through::refs(side.value.view(), &self.relocated),
            ),
            Some(Around::Differs(text, value, refs)) => {
                for (reason, message) in notes {
                    proposal.unassessed(reason, message);
                }
                (text, value, refs)
            }
        };
        if output {
            // An output where the operation declares none adds to what callers receive.
            proposal.change(if operation.output().is_some() {
                Change::Dangerous
            } else {
                Change::NonBreaking
            });
            proposal.output = Some(text);
        } else {
            let skip = side.unjudged.keys().map(String::as_str).collect();
            proposal.change(self.classify(operation, value.view(), &text, &skip));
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
        let Some(existing) = existing.map(|s| s.json()) else {
            let refs = through::refs(side.value.view(), &self.relocated);
            return Ok(Around::Differs(
                side.text.to_string(),
                side.value.clone(),
                refs,
            ));
        };
        let existing = existing.view();
        let members: BTreeSet<&str> = side.unjudged.keys().map(String::as_str).collect();
        let blank = |schema: JsonRef<'_>| through::rewrite(schema, &members, |_| Some("{}".into()));
        let (Some(offered), Some(held)) = (blank(side.value.view()), blank(existing)) else {
            return Ok(Around::Unjudged(BTreeSet::new()));
        };
        through::charge(&self.sides, offered.len() + held.len())?;
        let parse = |text: &str| {
            JsonValue::parse(text.as_bytes())
                .map_err(|_| Error::new(ErrorKind::Limit, "pull-result-limit"))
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
        if verdict != Verdict::Same {
            if alignment.ambiguous() {
                return Ok(Around::Ambiguous(leaves));
            }
            if let Some(renamed) = self.compare_renamed(&offered, &held, alignment)? {
                if renamed.verdict == Verdict::Unassessed {
                    return Ok(Around::Ambiguous(leaves));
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
                .ok_or_else(|| Error::new(ErrorKind::Limit, "pull-result-limit"))?;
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
                let value = parse(&text)?;
                Ok(Around::Differs(text, value, refs))
            }
        }
    }

    /// The change a new input schema makes for callers of the old one, as the source-puller
    /// interface defines `change`: adding optional members only is non-breaking; leaving
    /// out a member, or requiring a new one at any depth, is breaking, since a caller that
    /// satisfied the old input may fail; anything else is dangerous. `new` is the input
    /// pull would write, as JSON text `text`, whose references resolve in the offered
    /// document; the members in `skip` keep the operation's own schema and are not
    /// compared. Once per operation and new input.
    fn classify(
        &self,
        operation: &openbindings::Operation,
        new: JsonRef<'_>,
        text: &str,
        skip: &BTreeSet<&str>,
    ) -> Change {
        let pair = (
            operation.key().to_owned(),
            text.to_owned(),
            skip.iter().map(|m| (*m).to_owned()).collect(),
        );
        if let Some(change) = self.classified.borrow().get(&pair) {
            return *change;
        }
        let change = self.classify_input(operation, new, skip);
        self.classified.borrow_mut().insert(pair, change);
        change
    }
    fn classify_input(
        &self,
        operation: &openbindings::Operation,
        new: JsonRef<'_>,
        skip: &BTreeSet<&str>,
    ) -> Change {
        let Some(old) = operation.input().map(|s| s.json()) else {
            return Change::Dangerous;
        };
        let closed = |schema: JsonRef<'_>| {
            schema.get("type").and_then(|t| t.as_str()) == Some("object")
                && schema.get("additionalProperties").and_then(|a| a.as_bool()) == Some(false)
        };
        if !closed(old.view()) || !closed(new) {
            return Change::Dangerous;
        }
        let names = |schema: JsonRef<'_>, member: &str| -> BTreeSet<String> {
            match schema.get(member) {
                Some(value) if value.kind() == JsonKind::Object => value
                    .members()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m.name.as_str().map(str::to_owned))
                    .collect(),
                Some(value) => value
                    .elements()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.as_str().map(str::to_owned))
                    .collect(),
                None => BTreeSet::new(),
            }
        };
        let (old_members, new_members) =
            (names(old.view(), "properties"), names(new, "properties"));
        let (old_required, new_required) = (names(old.view(), "required"), names(new, "required"));
        if !old_members.is_subset(&new_members) || !new_required.is_subset(&old_required) {
            return Change::Breaking;
        }
        let compared = || old_members.iter().filter(|m| !skip.contains(m.as_str()));
        let same = compared().all(|member| {
            let offered =
                property(new, member).map(|node| self.offered_context.schema(node.to_owned()));
            let existing =
                property(old.view(), member).map(|node| self.original.schema(node.to_owned()));
            self.compare(offered.as_ref(), existing.as_ref()).0 == Verdict::Same
        });
        if same {
            return Change::NonBreaking;
        }
        let deeper = compared().any(|member| {
            matches!(
                (property(old.view(), member), property(new, member)),
                (Some(old), Some(new)) if self.breaking_members(old, new)
            )
        });
        if deeper {
            Change::Breaking
        } else {
            Change::Dangerous
        }
    }
    /// Whether the new schema requires a member the old one did not, somewhere a value
    /// both describe reaches: in an object schema's `required`, through `properties` and an
    /// array's `items`. A reference spelled alike on both sides is a leaf, judged at the
    /// schema's own entry, as the comparison judges it; one spelled differently is followed
    /// into its side's `schemas`, each pair of spellings once, so a cycle ends. A
    /// reference's sibling keywords, and every other keyword, prove nothing either way.
    fn breaking_members<'v>(&'v self, old: JsonRef<'v>, new: JsonRef<'v>) -> bool {
        let original = self.interface.document().value();
        let names = |schema: JsonRef<'_>| -> BTreeSet<String> {
            schema
                .get("required")
                .and_then(|r| r.elements())
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect()
        };
        let mut followed = BTreeSet::new();
        let mut pending = vec![(old, new)];
        while let Some((old, new)) = pending.pop() {
            if check(self.control).is_err() {
                return false;
            }
            match (reference(old), reference(new)) {
                (Some(a), Some(b)) if a == b => {}
                (None, None) => {
                    let removed = old
                        .get("properties")
                        .and_then(|p| p.members())
                        .into_iter()
                        .flatten()
                        .filter_map(|m| m.name.as_str())
                        .any(|name| property(new, name).is_none());
                    if removed || !names(new).is_subset(&names(old)) {
                        return true;
                    }
                    for member in new
                        .get("properties")
                        .and_then(|p| p.members())
                        .into_iter()
                        .flatten()
                    {
                        if let Some(name) = member.name.as_str()
                            && let Some(old) = property(old, name)
                        {
                            pending.push((old, member.value));
                        }
                    }
                    for key in ["items", "additionalProperties", "contains"] {
                        if let (Some(a), Some(b)) = (old.get(key), new.get(key)) {
                            pending.push((a, b));
                        }
                    }
                    for key in ["allOf", "oneOf", "anyOf", "prefixItems"] {
                        if let (Some(a), Some(b)) = (
                            old.get(key).and_then(|v| v.elements()),
                            new.get(key).and_then(|v| v.elements()),
                        ) && a.len() == b.len()
                        {
                            pending.extend(a.zip(b));
                        }
                    }
                }
                (a, b) => {
                    if !followed.insert((a.map(str::to_owned), b.map(str::to_owned))) {
                        continue;
                    }
                    let old = match a {
                        Some(a) => resolved(original, a),
                        None => Some(old),
                    };
                    let new = match b {
                        Some(b) => resolved(&self.offered, b),
                        None => Some(new),
                    };
                    if let (Some(old), Some(new)) = (old, new) {
                        pending.push((old, new));
                    }
                }
            }
        }
        false
    }

    /// Offer one target no existing binding of the source binds.
    fn offer(&mut self, index: usize) -> Result<(), Error> {
        let unit = &self.prepared.units[index];
        let key = match unit.key.as_deref() {
            Some(key) if !self.key_prefix.is_empty() => {
                self.room(self.key_prefix.len().saturating_add(key.len()))?;
                Some(Cow::Owned(format!("{}{key}", self.key_prefix)))
            }
            key => key.map(Cow::Borrowed),
        };
        let key = key.as_deref();
        let projection = match (&unit.profile, &self.projections[index]) {
            (Err(reason), _) | (Ok(_), Some(Err(reason))) => {
                let message = self.explained(unit, reason)?;
                return self.omit(key, reason, &message, unit);
            }
            (Ok(_), Some(Ok(projection))) => projection,
            (Ok(_), None) => {
                return self.omit(key, "profile-unsupported", PROFILE_UNSUPPORTED, unit);
            }
        };
        let Some(key) = key else {
            return self.omit(None, "operation-key-unresolved", KEY_UNRESOLVED, unit);
        };
        let binding_key = format!("{key}.{}", self.source);
        // The key is never changed to avoid a binding that holds it; the report names that
        // binding and its source, which may be this one's own unmatched binding.
        if let Some(holder) = self.interface.binding(&binding_key) {
            let message = format!(
                "The document already has binding {binding_key}, bound to source {}, under this target's generated key.",
                holder.source_key()
            );
            return self.omit_holding(
                Some(key),
                "binding-key-occupied",
                &message,
                unit,
                Some(&binding_key),
            );
        }
        let data = projection.data.text().to_owned();
        let losses = projection.losses.clone();
        let dropped = projection.dropped.clone();
        let unsent_constants = projection.unsent_constants.clone();
        let octets = projection.octets.clone();
        let urlencoded = projection.urlencoded;
        let legacy_binary = projection.legacy_binary.clone();
        let schema_needs = projection.needs.clone();
        let body_reason = projection.body_reason.clone();
        let notes = projection.notes.clone();
        let reached = self.reach(index, true, true);
        let (realized, reused) = match self.interface.resolve_operation(key) {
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
                            self.reached.extend(reached.iter().cloned());
                            return self.schema_conflict(key, &schema);
                        }
                        Verdict::Unassessed => {
                            return self.omit(
                                Some(key),
                                "comparison-unavailable",
                                COMPARISON,
                                unit,
                            );
                        }
                    }
                }
                let operation = self.operation(index)?;
                self.operations.insert(key.to_owned(), operation);
                self.needed.extend(reached.iter().cloned());
                (key.to_owned(), false)
            }
            Some(existing) => match self.reuse(&existing, index) {
                // The binding realizes the existing operation and carries no schema, so the
                // report relies only on the entries the comparison kept as leaves.
                (Verdict::Same, leaves) => {
                    self.reached.extend(leaves);
                    (existing.key().to_owned(), true)
                }
                (Verdict::Different, _) => {
                    self.reached.extend(reached.iter().cloned());
                    return self.conflict(key, &existing, index);
                }
                (Verdict::Unassessed, _) => {
                    return self.omit(Some(key), "comparison-unavailable", COMPARISON, unit);
                }
            },
        };
        if !reused {
            self.reached.extend(reached);
        }
        let binding = object(BTreeMap::from([
            ("operation", text(&realized)?),
            ("source", text(self.source)?),
            ("data", Json(data)),
        ]))?;
        self.bindings.insert(binding_key.clone(), binding);
        let mut entry = BTreeMap::from([
            ("binding", text(&binding_key)?),
            ("operation", text(&realized)?),
        ]);
        if reused {
            entry.insert("reused", Json::boolean(true));
        }
        if !notes.is_empty()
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
                entries.push(object(BTreeMap::from([
                    (
                        "reasonCode",
                        text(&crate::qualified("operation-id-not-used"))?,
                    ),
                    ("message", text(&note)?),
                ]))?);
            }
            for (code, message) in &notes {
                entries.push(object(BTreeMap::from([
                    ("reasonCode", text(&crate::qualified(code))?),
                    ("message", text(message)?),
                ]))?);
            }
            for name in &legacy_binary {
                let message = format!(
                    "The OpenAPI 3.1 form member {} uses format: binary. It has no encoding meaning in OpenAPI 3.1 (OA31-078, OA31-079). Use contentMediaType for raw binary data.",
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
                    for name in &octets {
                        entries.push(object(BTreeMap::from([
                            ("reasonCode", text(&crate::qualified(code))?),
                            ("message", text(&format!(
                                "The form member {} takes canonical Base64. {} Its other schema constraints are left out.",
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
                        entries.push(object(BTreeMap::from([
                            ("reasonCode", text(&crate::qualified(code))?),
                            ("message", text(&parameter.sentence(constant))?),
                            ("details", object(details)?),
                        ]))?);
                    }
                    continue;
                }
                // A schema left out, or an optional body none can be sent under, names
                // what the references it depends on need.
                let needs = match *code {
                    projection::SCHEMA_LOSS => Some(schema_needs.clone()),
                    projection::BODY_LOSS => Some(crate::needs::of_body(
                        &self.prepared.document,
                        &unit.operation,
                        self.prepared.kind,
                        self.control,
                    )?),
                    _ => None,
                };
                let mut message = projection::loss_message(code).to_owned();
                if let Some(cause) = needs.as_ref().and_then(|n| n.sentence()) {
                    message = cause;
                } else if *code == projection::BODY_LOSS
                    && let Some(reason) = &body_reason
                {
                    message = format!("{reason} The input leaves out the optional body.");
                }
                entries.push(object(BTreeMap::from([
                    ("reasonCode", text(&crate::qualified(code))?),
                    ("message", text(&message)?),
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
        let entry = BTreeMap::from([
            ("status", text("conflict")?),
            ("reasonCode", text(&crate::qualified("operation-conflict"))?),
            ("message", text(CONFLICT)?),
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
        let entry = BTreeMap::from([
            ("status", text("conflict")?),
            ("reasonCode", text(&crate::qualified("schema-conflict"))?),
            ("message", text(SCHEMA_CONFLICT)?),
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
    fn explained(&self, unit: &analysis::Unit, reason: &str) -> Result<String, Error> {
        explained(self.prepared, unit, reason, self.control)
    }
    /// An implementation-unsupported omission of one target, or an exclusion when a kind
    /// rule leaves it out ([`EXCLUSIONS`]), which names that rule.
    fn omit(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
    ) -> Result<(), Error> {
        self.omit_holding(key, reason, message, unit, None)
    }
    /// [`Self::omit`], with `details.binding` labelling the binding that holds the target's
    /// binding key, when one does.
    fn omit_holding(
        &mut self,
        key: Option<&str>,
        reason: &str,
        message: &str,
        unit: &analysis::Unit,
        holder: Option<&str>,
    ) -> Result<(), Error> {
        // A reason several rules decide names the one that applies to this target.
        let excluded = match exclusion(reason) {
            Some((rule, _)) => Some(self.rule(unit, reason, rule)?),
            None => None,
        };
        let mut details = BTreeMap::from([("target", text(&unit.source_ref)?)]);
        if let Some(holder) = holder {
            details.insert("binding", text(&format!("bindings/{holder}"))?);
        }
        let mut entry = BTreeMap::from([
            (
                "status",
                text(if excluded.is_some() {
                    "excluded"
                } else {
                    "implementation-unsupported"
                })?,
            ),
            ("reasonCode", text(&crate::qualified(reason))?),
            ("message", text(message)?),
            ("details", object(details)?),
        ]);
        if let Some(rule) = excluded {
            entry.insert("rule", text(rule)?);
        }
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
    /// The rule that leaves `unit` out for `reason`, whose first rule is `first`: of the
    /// rules a reason may come from, the one that applies to the target.
    fn rule(
        &self,
        unit: &analysis::Unit,
        reason: &str,
        first: &'static str,
    ) -> Result<&'static str, Error> {
        if let Some((rule, _)) =
            analysis::unusable_parameter(&unit.operation, reason, self.control)?
        {
            return Ok(rule);
        }
        Ok(match reason {
            // The 3.0 kind's own rule replaces OA31-084 (OA30-019).
            FORM_PART if self.prepared.kind == crate::Kind::OpenApi30 => "OA30-019",
            analysis::TEMPLATE_UNMATCHED | analysis::DECLARATION_UNUSABLE => {
                match analysis::declaration_defect(
                    &self.prepared.document,
                    &unit.operation,
                    self.control,
                )? {
                    Some(defect) => defect.rule,
                    None => first,
                }
            }
            _ => first,
        })
    }
    /// An `excluded` omission of each optional parameter of a target pull can offer that a
    /// kind rule makes unsendable, so it is left out of the operation's input: reported on
    /// every pull, whether the target is added, judged or already bound, naming the
    /// parameter, its location and the rule.
    fn unsent_parameters(&mut self, index: usize) -> Result<(), Error> {
        let unit = &self.prepared.units[index];
        let Some(Ok(projection)) = &self.projections[index] else {
            return Ok(());
        };
        let mut entries = Vec::new();
        for dropped in &projection.dropped {
            let mut details = BTreeMap::from([("target", text(&unit.source_ref)?)]);
            details.insert("in", text(dropped.location)?);
            details.insert("name", text(&dropped.name)?);
            let mut entry = BTreeMap::from([
                ("status", text("excluded")?),
                (
                    "reasonCode",
                    text(&crate::qualified(projection::PARAMETER_LOSS))?,
                ),
                ("message", text(&dropped.sentence(false))?),
                ("details", object(details)?),
            ]);
            if let Some(rule) = dropped.rule {
                entry.insert("rule", text(rule)?);
            }
            entries.push(object(entry)?);
        }
        for entry in entries {
            self.charge(&entry)?;
            self.omitted.push(entry);
        }
        Ok(())
    }
    /// The operation a pull adds for target `index`: the Operation Object's documentation,
    /// the natural input and the output the success responses yield.
    fn operation(&self, index: usize) -> Result<Json, Error> {
        let unit = &self.prepared.units[index];
        let Some(Ok(projection)) = &self.projections[index] else {
            return Err(Error::new(ErrorKind::Limit, "result-limit"));
        };
        let metadata = &unit.metadata;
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
        fields.insert("input", Json(projection.input.clone()));
        if let Some(output) = &projection.output {
            fields.insert("output", Json(output.clone()));
        }
        object(fields)
    }

    /// Account for conflicting evidence before writing any schema proposal. Pairs reached
    /// through another pair's schema are observed once, so cycles do not repeat work.
    fn schema_correspondences(&self) -> Result<renames::Correspondences, Error> {
        let mut matches = self.correspondences.take();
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
            matches.uncertain(&alignment);
            pending.extend(alignment.pairs);
        }
        Ok(matches)
    }

    fn finish(mut self, limit: usize) -> Result<PullResult, Error> {
        // An existing schema is listed once, at the name its dependent references use.
        let matches = self.schema_correspondences()?;
        let mut work: Vec<_> = self
            .reached
            .iter()
            .map(|key| (key.clone(), key.clone()))
            .collect();
        work.extend(self.active_renames.borrow().iter().cloned());
        let mut listed = BTreeSet::new();
        let mut schemas = Vec::new();
        while let Some((from, to)) = work.pop() {
            check(self.control)?;
            let (Some(relocated), Some(held)) =
                (self.relocated.get(&from), self.interface.schema(&to))
            else {
                continue;
            };
            if !listed.insert(to.clone()) {
                continue;
            }
            if matches.ambiguous(&from, &to) {
                let message = matches.message(&from, &to);
                schemas.push((to, unassessed(renames::AMBIGUOUS, &message)?));
                continue;
            }
            let offered = self
                .offer_at(&format!("/schemas/{from}"))
                .expect("relocated schema");
            let held = self.original.schema(held.json());
            let (mut verdict, mut leaves) = if from == to {
                self.schema_verdict(&from)
            } else {
                self.compare(Some(&offered), Some(&held))
            };
            let mut renamed = None;
            if verdict != Verdict::Same {
                let alignment = self.align_refs(offered.schema().view(), held.schema().view())?;
                if alignment.ambiguous() {
                    schemas.push((to, unassessed(renames::AMBIGUOUS, renames::AMBIGUITY)?));
                    continue;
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
            work.extend(leaves.into_iter().map(|key| (key.clone(), key)));
            let entry = match verdict {
                Verdict::Same => BTreeMap::from([("status", text("current")?)]),
                Verdict::Unassessed => unassessed("comparison-unavailable", COMPARISON)?,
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
                    let before = held.schema().view();
                    let after = renamed
                        .as_ref()
                        .map_or(offered.schema(), |side| &side.value)
                        .view();
                    let change = if self.breaking_members(before, after) {
                        Change::Breaking
                    } else if only_optional_additions(before, after) {
                        Change::NonBreaking
                    } else {
                        Change::Dangerous
                    };
                    let message = schema_differences("The proposed schema", before, after);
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
            schemas.push((to, entry));
        }
        schemas.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, mut entry) in schemas {
            entry.insert("schema", text(&key)?);
            let entry = object(entry)?;
            self.charge(&entry)?;
            self.existing.push(entry);
        }
        let mut added_schemas = BTreeMap::new();
        for key in &self.needed {
            if !self.has_schema(key)
                && let Some(relocated) = self.relocated.get(key)
            {
                added_schemas.insert(key.clone(), Json(relocated.schema.clone()));
            }
        }
        for name in &self.prepared.webhooks {
            let entry = object(BTreeMap::from([
                ("status", text("excluded")?),
                ("reasonCode", text(&crate::qualified("webhook-excluded"))?),
                ("message", text(WEBHOOK)?),
                ("rule", text(WEBHOOK_RULE)?),
                (
                    "details",
                    object(BTreeMap::from([(
                        "target",
                        text(&format!(
                            "/webhooks/{}",
                            name.replace('~', "~0").replace('/', "~1")
                        ))?,
                    )]))?,
                ),
            ]))?;
            self.charge(&entry)?;
            self.omitted.push(entry);
        }
        let mut additions = BTreeMap::new();
        if !self.operations.is_empty() {
            additions.insert("operations", map(&self.operations)?);
        }
        if !added_schemas.is_empty() {
            additions.insert("schemas", map(&added_schemas)?);
        }
        if !self.bindings.is_empty() {
            additions.insert("bindings", map(&self.bindings)?);
        }
        let additions = object(additions)?;
        if additions.0.len() > limit {
            return Err(Error::new(ErrorKind::Limit, "pull-result-limit"));
        }
        let exhaustive = self.prepared.exhaustive;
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
        // Entries were charged as they were written, so building stops early; the whole
        // encoded report, with its keys, arrays and separators, is held to the budget too.
        let report = object(report)?;
        if report.0.len() > limit {
            return Err(Error::new(ErrorKind::Limit, "pull-report-limit"));
        }
        let result = object(BTreeMap::from([
            ("additions", additions),
            ("report", report),
        ]))?;
        // The only parse of the result; every part above was encoded once.
        JsonValue::parse(result.0)
            .ok()
            .and_then(|result| PullResult::from_json(result).ok())
            .ok_or_else(|| Error::new(ErrorKind::Limit, "result-limit"))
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
) -> Result<String, Error> {
    let document = &prepared.document;
    let operation = &unit.operation;
    let needs = crate::needs::of_target(document, operation, prepared.kind, control)?;
    if reason == "operation-description-unavailable"
        && let Some(cause) = needs.sentence()
    {
        return Ok(cause);
    }
    let mut message = profile_message(reason).to_owned();
    let mut add = |said: &str| {
        message.push(' ');
        message.push_str(said);
    };
    match reason {
        analysis::PARAMETER_REPEATED => {
            if let Some(repeated) = analysis::repeated(document, operation, control)? {
                add(&repeated.sentence());
            }
        }
        analysis::TEMPLATE_UNMATCHED | analysis::DECLARATION_UNUSABLE => {
            if let Some(defect) = analysis::declaration_defect(document, operation, control)? {
                add(&defect.sentence);
            } else if let Ok(d) = operation.describe()
                && let Some(said) = analysis::unmatched_template(operation.path(), &d.parameters)
            {
                add(&said);
            }
        }
        "cookie-array-unusable" => {
            if let Ok(d) = operation.describe()
                && let Some(param) = d
                    .parameters
                    .iter()
                    .find(|p| p.required() && analysis::array_cookie(document, prepared.kind, p))
            {
                return Ok(format!(
                    "The required cookie parameter {} is an array and cannot be sent as a single cookie pair (OA31-072).",
                    crate::stop::quoted(param.name())
                ));
            }
        }
        "response-media-key-unusable" => {
            if let Ok(description) = operation.describe() {
                for response in &description.responses {
                    let keys: BTreeSet<_> = response
                        .media
                        .iter()
                        .map(|m| m.media_type.as_str())
                        .collect();
                    if let Some(content) = response.declaration.target.get("content")
                        && let Some((key,_)) = content.members().into_iter().flatten().find(|(key, _)| {
                            !keys.contains(key) || !matches!(crate::media::accept(std::iter::once(*key)), Ok(Some(field)) if analysis::field_value(&field))
                        }) {
                        return Ok(format!("Response {} declares the unusable media key {} (OA31-105).", response.status, crate::stop::quoted(key)));
                    }
                }
            }
        }
        "operation-description-unavailable" => {
            if let Some(said) = analysis::description_failure(operation) {
                add(&said);
            }
        }
        "security-header-unusable" | "security-scheme-excluded" | "security-unimplemented" => {
            if let Some(said) = analysis::unusable_security(document, operation, reason, control)? {
                add(&said);
            }
        }
        _ => {}
    }
    if let Some((_, said)) = analysis::unusable_parameter(operation, reason, control)? {
        add(&said);
    }
    // The request media or form at fault, by the target's profile.
    if let Ok(profile) = &unit.profile
        && let Some(body) = &profile.body
    {
        match reason {
            FORM_CONTENT_TYPE | FORM_HEADER | FORM_PART | projection::FORM_UNIMPLEMENTED => {
                match body.form_defect(None) {
                    Some(defect) => add(&defect.sentence),
                    None => {
                        if let Some(said) = body.form_unprojected(None) {
                            add(&said);
                        }
                    }
                }
            }
            CHARSET_UNSENDABLE => {
                if let Some(key) = body.unsendable_charset() {
                    add(&format!(
                        "The first such key is {}.",
                        crate::stop::quoted(key)
                    ));
                }
            }
            "request-media-unchosen" | MEDIA_UNUSABLE => add(&body.unchosen(None)),
            "request-media-unimplemented" => add(&format!(
                "The client cannot read one of its keys as a media type, such as one holding * in a token; the keys are {}.",
                body.keys()
            )),
            _ => {}
        }
    }
    if let Some(sentence) = needs.sentence() {
        add(&sentence);
    }
    Ok(message)
}

/// The rule of the kinds that leaves webhooks out of the targets; the 3.0 kind
/// incorporates it.
const WEBHOOK_RULE: &str = "OA31-025";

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
const KIND_RULES: [(&str, &str); 4] = [
    (
        "operation-description-unavailable",
        "The operation cannot be described here: a declaration it depends on is malformed, or holds a reference that does not resolve here, which may make it unusable (OA31-023), or is one this implementation does not read.",
    ),
    (
        "server-profile-unimplemented",
        "No effective server can be used: each is one this implementation cannot send to, or one a kind rule makes unusable.",
    ),
    (
        crate::projection::FORM_UNIMPLEMENTED,
        "No body is offered under the required request body's form media: this implementation offers a form only when it can send every member its schema declares.",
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
) -> String {
    let mut said = Vec::new();
    if let Some(data) = &proposal.data
        && let Ok(new) = JsonValue::parse(data.as_bytes())
    {
        said.push(data_changes(raw, new.view()));
    }
    for (side, schema, existing) in [
        ("input", &proposal.input, operation.input()),
        ("output", &proposal.output, operation.output()),
    ] {
        if let Some(schema) = schema
            && let Ok(new) = JsonValue::parse(schema.as_bytes())
        {
            said.push(schema_changes(
                side,
                existing.map(|s| s.json()).as_ref().map(JsonValue::view),
                new.view(),
            ));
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
fn data_changes(old: JsonRef<'_>, new: JsonRef<'_>) -> String {
    let same = |a: Option<JsonRef<'_>>, b: Option<JsonRef<'_>>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.to_owned().semantic_eq(&b.to_owned()) == Some(true),
        _ => false,
    };
    let mut parts = Vec::new();
    let members: Vec<String> = ["path", "method", "media"]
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
        return "The binding's data differs from what pull now writes.".to_owned();
    }
    let first = parts.remove(0);
    let lead = if first.starts_with("its ") {
        format!("The binding's data changes {first}")
    } else {
        format!("The binding's data {first}")
    };
    if parts.is_empty() {
        format!("{lead}.")
    } else {
        format!("{lead}, and {}.", parts.join(", and "))
    }
}

/// What changes between an operation's input or output (`side`) and the schema a pull
/// proposes: the members its object schema gains, loses or changes, and the members it now
/// requires or no longer requires. Other differences name the changed keyword.
fn schema_changes(side: &str, old: Option<JsonRef<'_>>, new: JsonRef<'_>) -> String {
    let Some(old) = old else {
        return format!("The operation gains an {side}.");
    };
    schema_differences(&format!("The operation's {side}"), old, new)
}

fn only_optional_additions(old: JsonRef<'_>, new: JsonRef<'_>) -> bool {
    let closed = |s: JsonRef<'_>| {
        s.get("type").and_then(|v| v.as_str()) == Some("object")
            && s.get("additionalProperties").and_then(|v| v.as_bool()) == Some(false)
    };
    let Some(after) = new.get("properties") else {
        return false;
    };
    if !closed(old) || !closed(new) {
        return false;
    }
    let before = old.get("properties");
    let Some(after_count) = after.members().map(|m| m.len()) else {
        return false;
    };
    let before_members = before.and_then(|v| v.members());
    if before_members.as_ref().map_or(0, |m| m.len()) >= after_count {
        return false;
    }
    let unchanged = |member: openbindings::JsonMember<'_>, object: JsonRef<'_>| {
        member
            .name
            .as_str()
            .and_then(|name| object.get(name))
            .is_some_and(|value| {
                member.value.to_owned().semantic_eq(&value.to_owned()) == Some(true)
            })
    };
    before_members
        .into_iter()
        .flatten()
        .all(|m| unchanged(m, after))
        && old
            .members()
            .zip(new.members())
            .is_some_and(|(before_keys, after_keys)| {
                before_keys.len() + usize::from(before.is_none()) == after_keys.len()
                    && before_keys
                        .into_iter()
                        .all(|m| m.name.as_str() == Some("properties") || unchanged(m, new))
            })
}

/// Report JSON Pointers relative to the two schemas. Keep the changed required
/// names beside their keyword. The stack visits only corresponding objects.
fn schema_differences(subject: &str, old: JsonRef<'_>, new: JsonRef<'_>) -> String {
    let mut work = vec![(String::new(), Some(old), Some(new))];
    let mut changes = Vec::new();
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
    if changes.len() > 6 {
        return format!(
            "{subject} {} and has other differences.",
            changes[..6].join(", ")
        );
    }
    format!("{subject} {}.", changes.join(", "))
}

/// The `$ref` a schema holds, as written.
fn reference(schema: JsonRef<'_>) -> Option<&str> {
    schema.get("$ref").and_then(|r| r.as_str())
}
/// The `schemas` entry a reference `#/schemas/<key>` names in `document`.
fn resolved<'d>(document: &'d JsonValue, spelled: &str) -> Option<JsonRef<'d>> {
    spelled
        .strip_prefix('#')
        .filter(|at| at.starts_with("/schemas/"))
        .and_then(|at| document.at(at))
}
/// A closed object schema's property schema.
fn property<'v>(schema: JsonRef<'v>, member: &str) -> Option<JsonRef<'v>> {
    schema.get("properties").and_then(|p| p.get(member))
}

/// Whether a member map is one pull writes for some state of the target: `body` names
/// `body`, and each parameter slot names the parameter's own name, qualified by its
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
            return member.value.as_str() == Some("body");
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
/// adaptation an author writes; without `media` too when `media` is the author's.
fn meaningful(data: JsonRef<'_>, media: bool) -> Result<JsonValue, Error> {
    let mut out = String::from("{");
    let mut first = true;
    for member in data.members().into_iter().flatten() {
        let Some(name) = member.name.as_str() else {
            continue;
        };
        if name.starts_with("x-")
            || matches!(name, "output" | "failure")
            || (media && name == "media")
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
    JsonValue::parse(out).map_err(|_| Error::new(ErrorKind::Limit, "result-limit"))
}
/// What pull would write, keeping the binding's response adaptation and `x-` members, and
/// its `media` in place of pull's when `media` is the author's, as JSON text.
fn with_authored(data: JsonRef<'_>, written: JsonRef<'_>, media: bool) -> Result<String, Error> {
    let authored = data.members().into_iter().flatten().filter(|member| {
        member
            .name
            .as_str()
            .is_some_and(|name| name.starts_with("x-") || matches!(name, "output" | "failure"))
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
    out.push('}');
    Ok(out)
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
            for slot in member.value.members().into_iter().flatten() {
                let name = slot.name.as_str().unwrap_or_default();
                if profile.declares(&location, name) {
                    slots.push((name.to_owned(), J::Raw(slot.value.text().to_owned())));
                } else {
                    changed = true;
                }
            }
            locations.push((location, J::Obj(slots)));
        }
        // Each required parameter's slot as pull writes it, from the projected member map.
        let projected = projection.data.get("input");
        for location in LOCATIONS {
            let written = projected.and_then(|m| m.get(location));
            for slot in written.and_then(|w| w.members()).into_iter().flatten() {
                let Some(name) = slot.name.as_str() else {
                    continue;
                };
                if !requires(profile, location, name) {
                    continue;
                }
                let present = map.get(location).is_some_and(|slots| {
                    slots.members().into_iter().flatten().any(|s| {
                        s.name.as_str().is_some_and(|n| {
                            if location == "header" {
                                n.eq_ignore_ascii_case(name)
                            } else {
                                n == name
                            }
                        })
                    })
                });
                if present {
                    continue;
                }
                changed = true;
                let value = J::Raw(slot.value.text().to_owned());
                match locations.iter_mut().find(|(l, _)| l == location) {
                    Some((_, J::Obj(slots))) => slots.push((name.to_owned(), value)),
                    _ => locations
                        .push((location.to_owned(), J::Obj(vec![(name.to_owned(), value)]))),
                }
            }
        }
        if profile.body_required && map.get("body").is_none() {
            changed = true;
            locations.push(("body".into(), J::Str("body".into())));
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
    if !changed {
        return None;
    }
    for member in raw.members().into_iter().flatten() {
        let Some(name) = member.name.as_str() else {
            continue;
        };
        match name {
            "media" => {}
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

/// Whether a call would admit binding data, given as JSON text, for the target: data the
/// kind and this implementation act on, which the call then checks against the target as
/// [`BindingData::unusable`] does, the one test both use, before it reads its input.
fn usable(data: &str, profile: &analysis::Profile) -> bool {
    let Ok(value) = JsonValue::parse(data) else {
        return false;
    };
    BindingData::read(value.view()).is_ok_and(|data| data.unusable(profile).is_none())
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

/// The exact JSON text of one part of a pull result. Parts are encoded once and composed
/// by copying text, so the result is parsed once, when the pull finishes; composing
/// [`JsonValue`]s would re-parse every nested part at each level.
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
                .all(|e| e["status"] == "stale" && e["change"] == "non-breaking"),
            "{report}"
        );
        // One comparison of the input slot, then one of each common property, once.
        assert_eq!(provider.comparisons.load(Ordering::Relaxed), 1 + PROPERTIES);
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
                r#"{"path":"/pets/{petId}","method":"post","input":{"path":{"petId":"id"},"body":"body"}}"#,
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
                r#"{"path":"/pets/{petId}","method":"delete","input":{"path":{"petId":"id"},"body":"body"}}"#,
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
            assert_eq!(usable(data, profile(method)), admitted, "{data}");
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
        // Half as many fit, each carrying the one shared constant.
        let half: serde_json_compat::Map<_, _> = (0..OPERATIONS / 2)
            .map(|n| (format!("/p{n}"), get.clone()))
            .collect();
        let mut description = description;
        description["paths"] = serde_json_compat::Value::Object(half);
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
        assert_eq!(bindings.len(), OPERATIONS / 2);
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
