//! Security policy for the private kinds. Source interpretation and HTTP encoding stay in the client.
//!
//! The kinds read a scheme's credential at context `credentials[<scheme name>]`, and the
//! caller's choice and origin grants at `configuration[<kind>.security]`.
use crate::{
    Kind, Options,
    analysis::Profile,
    challenge::{Challenge, Point},
};
use dynamic_openapi_client::{Credential, RequestBuilder};
use openbindings::{JsonRef, JsonValue, WorkControl};
use openbindings_invocation::InvocationError;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Bearer,
    Key,
}
impl Family {
    /// What a challenge says the credential is.
    fn description(self) -> &'static str {
        match self {
            Self::Bearer => "A bearer token, sent in the Authorization header.",
            Self::Key => "An API key, sent in the header the scheme declares.",
        }
    }
}
pub(crate) type Alternative = BTreeMap<String, Family>;

/// The operation and destination credentials are selected for. Unsecured operations read
/// no credentials.
pub(crate) struct Target<'a> {
    pub kind: Kind,
    /// The origin of the chosen destination, which credential grants must name.
    pub origin: &'a str,
    /// The configuration points this attempt already used, with the values it read there.
    /// A challenge asks for them again, unchanged.
    pub used: &'a [(&'a str, JsonRef<'a>)],
}

const MISSING: &str = "Supply the credentials of one of the operation's security alternatives, with the origins each may be sent to.";
const SELECT: &str = "The supplied credentials satisfy several of the operation's security alternatives; choose one.";
const CHOSEN: &str = "Supply the credentials of the chosen security alternative, with the origins each may be sent to.";

/// A branch title naming an alternative's schemes.
fn title(names: &[&str]) -> String {
    if names.is_empty() {
        "No credentials".to_owned()
    } else {
        names.join(" and ")
    }
}

pub(crate) fn apply(
    profile: &Profile,
    context: Option<&JsonValue>,
    target: Target<'_>,
    options: &Options,
    work: &dyn WorkControl,
    mut input: RequestBuilder,
) -> Result<RequestBuilder, InvocationError> {
    let fail = InvocationError::refused;
    let kind = target.kind;
    if !profile.security.iter().any(|a| !a.is_empty()) {
        if !profile.security.is_empty() {
            input = input.security(0);
        }
        return Ok(input);
    }
    let root = context.map(JsonValue::view);
    let configuration = member_object(root, "configuration")?;
    let point = member_object(configuration, kind.security_point())?;
    if let Some(p) = point {
        crate::analysis::object(p, &["schemes", "origins"]).map_err(|_| fail())?;
    }
    let origin = target.origin;
    let credentials = member_object(root, "credentials")?;
    let has = |name: &str| credentials.and_then(|c| c.get(name)).is_some();
    let origins = member_object(point, "origins")?;
    // Only challenges need the sorted, deduplicated public choice inventory.
    // Successful attempts compare borrowed source keys without rebuilding it.
    let choice_inventory = std::cell::OnceCell::new();
    let choices = || {
        choice_inventory.get_or_init(|| {
            profile
                .security
                .iter()
                .enumerate()
                .rev()
                .map(|(i, a)| (a.keys().map(String::as_str).collect(), i))
                .collect::<BTreeMap<Vec<&str>, usize>>()
        })
    };
    // A grant releases a credential only to caller-approved origins. Every supplied grant
    // is validated; one that does not name the destination refuses rather than prompting.
    let grant = |name: &str| {
        origins
            .and_then(|o| o.get(name))
            .map(|v| {
                let mut result = vec![];
                let mut matches_target = false;
                for v in v.elements().ok_or_else(fail)? {
                    if work.is_cancelled() {
                        return Err(InvocationError::cancelled());
                    }
                    let raw = v.as_str().ok_or_else(fail)?;
                    // Validate all supplied grants; the client performs the final target check.
                    matches_target |=
                        dynamic_openapi_client::uri::origin(raw).map_err(|_| fail())? == origin;
                    result.push(raw.to_owned());
                }
                if !matches_target {
                    return Err(fail());
                }
                Ok(result)
            })
            .transpose()
    };
    let selected = if let Some(s) = point.and_then(|p| p.get("schemes")) {
        // A supplied choice wins: an exact set of scheme names, `[]` for anonymous.
        let mut names = BTreeSet::new();
        for v in s.elements().ok_or_else(fail)? {
            if work.is_cancelled() {
                return Err(InvocationError::cancelled());
            }
            if !names.insert(v.as_str().ok_or_else(fail)?) {
                return Err(fail());
            }
        }
        profile
            .security
            .iter()
            .position(|a| {
                a.len() == names.len() && a.keys().map(String::as_str).eq(names.iter().copied())
            })
            .ok_or_else(fail)?
    } else {
        // Otherwise the alternatives whose every scheme has a credential decide: exactly
        // one that needs credentials is used; with none, the anonymous alternative.
        let mut satisfied: Option<usize> = None;
        let mut several = false;
        for (i, a) in profile.security.iter().enumerate() {
            if work.is_cancelled() {
                return Err(InvocationError::cancelled());
            }
            if a.is_empty() || !a.keys().all(|name| has(name)) {
                continue;
            }
            match satisfied {
                None => satisfied = Some(i),
                Some(first) if !profile.security[first].keys().eq(a.keys()) => {
                    several = true;
                    break;
                }
                Some(_) => {}
            }
        }
        if several {
            // The caller's own credentials leave the choice open: the caller chooses.
            return Err(challenge(
                SELECT,
                choices(),
                profile,
                &target,
                options,
                work,
            )?);
        }
        match satisfied.or_else(|| profile.security.iter().position(Alternative::is_empty)) {
            Some(index) => index,
            None => {
                // Nothing is satisfied and nothing is anonymous: any one alternative would
                // do. Supplied grants are still checked against the destination first.
                for name in choices().values().flat_map(|&i| profile.security[i].keys()) {
                    if work.is_cancelled() {
                        return Err(InvocationError::cancelled());
                    }
                    grant(name)?;
                }
                return Err(challenge(
                    MISSING,
                    choices(),
                    profile,
                    &target,
                    options,
                    work,
                )?);
            }
        }
    };
    input = input.security(selected);
    let index = selected;
    let selected = &profile.security[selected];
    if selected.is_empty() {
        return Ok(input);
    }
    let mut complete = true;
    for (name, family) in selected {
        if work.is_cancelled() {
            return Err(InvocationError::cancelled());
        }
        let material = credentials
            .and_then(|c| c.get(name))
            .map(|v| v.as_str().ok_or_else(fail))
            .transpose()?;
        let grant = grant(name)?;
        complete &= material.is_some() && grant.is_some();
        if let (Some(value), Some(origins)) = (material, grant) {
            let value = match family {
                Family::Bearer => Credential::bearer(value, origins),
                Family::Key => Credential::api_key(value, origins),
            };
            input = input.credential(name, value);
        }
    }
    if !complete {
        let names: Vec<&str> = selected.keys().map(String::as_str).collect();
        let chosen = BTreeMap::from([(names, index)]);
        return Err(challenge(CHOSEN, &chosen, profile, &target, options, work)?);
    }
    Ok(input)
}
/// A challenge offering `alternatives`, each with everything the next attempt needs to
/// use it: every credential it names and, at the security point, its exact scheme set and
/// a grant for each scheme. The points this attempt already used are required beside them.
/// Each branch requires its own scheme set, so an answer to one never satisfies another.
fn challenge(
    message: &str,
    alternatives: &BTreeMap<Vec<&str>, usize>,
    profile: &Profile,
    target: &Target<'_>,
    options: &Options,
    work: &dyn WorkControl,
) -> Result<InvocationError, InvocationError> {
    let used: Vec<_> = target
        .used
        .iter()
        .map(|(point, value)| (*point, Point::Same(*value)))
        .collect();
    let mut challenge = Challenge::new(message, &used, alternatives.len(), options.result_bytes)?;
    for (names, &index) in alternatives {
        if work.is_cancelled() {
            return Err(InvocationError::cancelled());
        }
        let credentials: Vec<_> = profile.security[index]
            .iter()
            .map(|(name, family)| (name.as_str(), family.description()))
            .collect();
        let point = Point::Security(names, target.origin);
        challenge.branch(
            Some(&title(names)),
            &credentials,
            &[(target.kind.security_point(), point)],
        )?;
    }
    challenge.finish()
}
fn member_object<'a>(
    parent: Option<JsonRef<'a>>,
    name: &str,
) -> Result<Option<JsonRef<'a>>, InvocationError> {
    let v = parent.and_then(|p| p.get(name));
    if v.is_some_and(|v| v.members().is_none()) {
        return Err(InvocationError::refused());
    }
    Ok(v)
}
