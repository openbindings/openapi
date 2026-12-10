//! Security selection and credentials. Source interpretation and HTTP encoding stay in the
//! client.
//!
//! A credential is read only from context `credentials[<destination origin>][<scheme>]`,
//! the entry for the canonical origin of the request's actual destination, and it is
//! placed only on requests to that origin: the client releases it to that origin alone and
//! removes it on a redirect to another. An alternative needing a bearer token is usable
//! only at an `https` or guaranteed direct loopback destination. A supplied `security`
//! set naming a usable alternative wins. Otherwise the request uses the sole usable
//! alternative whose every scheme has a credential for the destination. When nothing is
//! satisfied and an anonymous alternative exists, the request uses it. In other cases
//! the caller chooses.
use crate::Message;
use crate::{
    DirectLoopback, Options,
    analysis::Profile,
    challenge::{Challenge, Credentials, Secret, offered},
    context::{Destination, Supplied},
    request::Totals,
    stop::{Stop, quoted, refused_because},
};
use dynamic_openapi_client::{Credential, RequestBuilder};
use openbindings::{JsonRef, WorkControl};
use openbindings_invocation::InvocationError;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Bearer,
    /// HTTP Basic: `{username, password}`.
    Basic,
    /// An API key, in the location the scheme declares: `header`, `query` or `cookie`.
    Key(&'static str),
    /// An `http` scheme other than `basic` and `bearer`, which the kinds exclude
    /// (OA31-098): its alternative is unusable, so no credential is read or sent for it.
    Excluded,
    /// A `mutualTLS` scheme: a client certificate the host presents, never a value under
    /// its name (OA31-101). This implementation holds none, so its alternative is unusable
    /// (OA31-098) and nothing is read or sent for it.
    Certificate,
    /// A name no security scheme of the entry document answers to (OA31-022): its
    /// alternative is unusable (OA31-098), so nothing is read or sent for it.
    Undefined,
}
impl Family {
    /// What a challenge says the credential is.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Bearer => "A bearer token, sent in the Authorization header.",
            Self::Basic => {
                "A user name and password, sent in the Authorization header as HTTP Basic."
            }
            Self::Key("query") => "An API key, sent in the query parameter the scheme declares.",
            Self::Key("cookie") => "An API key, sent in the cookie the scheme declares.",
            Self::Key(_) => "An API key, sent in the header the scheme declares.",
            Self::Excluded => "A credential for an HTTP authentication scheme the kind excludes.",
            Self::Certificate => "A client certificate the host presents for the destination.",
            Self::Undefined => "A credential for a security scheme the document does not declare.",
        }
    }
    /// Whether a credential value can be sent in this family's place: a bearer token is a
    /// `b64token` (RFC 6750 section 2.1); an API key in a header is a field value (RFC 9110
    /// section 5.5) and in a cookie is cookie-octets (RFC 6265 section 4.1.1), each sent
    /// unchanged; one in the query is encoded as query values are.
    fn sendable(self, value: &str) -> bool {
        match self {
            Self::Basic | Self::Excluded | Self::Certificate | Self::Undefined => false,
            Self::Bearer => {
                let token = value.trim_end_matches('=');
                !token.is_empty()
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
            }
            Self::Key("header") => crate::analysis::field_value(value),
            // The client also takes a cookie-value in double quotes, which is not
            // cookie-octets.
            Self::Key("cookie") => crate::analysis::cookie_octets(value),
            Self::Key(_) => true,
        }
    }
    /// What a credential in this family's form is, as a refusal says it.
    fn form(self) -> &'static str {
        match self {
            Self::Basic => "an object of two strings, username and password",
            Self::Certificate => {
                "no value: a mutualTLS scheme takes a client certificate the host presents"
            }
            _ => "a string",
        }
    }
    /// Why a credential in this family's form may still be one that cannot be sent, as a
    /// refusal says it (OA31-101).
    fn unsendable(self) -> &'static str {
        match self {
            Self::Bearer => "a bearer token must be a b64token",
            Self::Basic => {
                "a user name cannot hold :, and neither a user name nor a password a control character"
            }
            Self::Key("header") => {
                "an API key in a header must be a field value: visible US-ASCII characters, space and tab, not beginning or ending with space or tab"
            }
            Self::Key("cookie") => "an API key in a cookie must be cookie-octets",
            Self::Key(_) | Self::Excluded | Self::Certificate | Self::Undefined => {
                "it cannot be placed where its scheme declares"
            }
        }
    }
    /// Whether a supplied credential is in this family's form: `{username, password}`, two
    /// strings, for HTTP Basic, and a string otherwise. A string holding an unpaired
    /// surrogate does not decode, so it is in no form.
    fn in_form(self, value: JsonRef<'_>) -> bool {
        match self {
            Self::Basic => value.members().is_some_and(|members| {
                let mut names = BTreeSet::new();
                members.into_iter().all(|m| {
                    matches!(m.name.as_str(), Some("username" | "password"))
                        && m.value.as_str().is_some()
                        && names.insert(m.name.text())
                }) && names.len() == 2
            }),
            // Never read, so in no form it could fail.
            Self::Excluded | Self::Undefined => true,
            // A client certificate is never a value: any value under its name is in no
            // form, and cannot be sent (OA31-101, OA31-127).
            Self::Certificate => false,
            _ => value.as_str().is_some(),
        }
    }
    /// The octets the client counts of a supplied value in this family's form, as it is
    /// given the value ([`Self::credential`]): HTTP Basic's user name and password, each in
    /// Unicode Normalization Form C, and otherwise the string.
    fn counted(self, value: JsonRef<'_>) -> usize {
        match self {
            Self::Basic => {
                let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
                ["username", "password"]
                    .into_iter()
                    .filter_map(|member| value.get(member)?.as_str())
                    .fold(0usize, |n, text| {
                        n.saturating_add(nfc.normalize(text).len())
                    })
            }
            Self::Excluded | Self::Certificate | Self::Undefined => 0,
            _ => value.as_str().map_or(0, str::len),
        }
    }
    /// The client credential for a supplied value in this family's form, released to
    /// `origins` alone, or `None` when it cannot be sent. HTTP Basic normalizes each of its
    /// strings to Unicode Normalization Form C before the client joins them, encodes them as
    /// UTF-8 and Base64 (RFC 7617 section 2); a user name holding `:`, or either holding a
    /// control character, cannot be sent.
    fn credential(self, value: JsonRef<'_>, origins: Vec<String>) -> Option<Credential> {
        if self == Self::Basic {
            let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
            let username = nfc.normalize(value.get("username")?.as_str()?);
            let password = nfc.normalize(value.get("password")?.as_str()?);
            if username.contains(':')
                || username
                    .chars()
                    .chain(password.chars())
                    .any(char::is_control)
            {
                return None;
            }
            return Some(Credential::basic(username, password, origins));
        }
        let value = value.as_str().filter(|v| self.sendable(v))?;
        Some(match self {
            Self::Key(_) => Credential::api_key(value, origins),
            Self::Excluded | Self::Certificate | Self::Undefined => return None,
            _ => Credential::bearer(value, origins),
        })
    }
}
/// OAuth endpoint references are relative to the server elected for this call.
pub(crate) struct OAuth2 {
    pub endpoints: Vec<(&'static str, String)>,
    /// The requested scopes and their descriptions, already encoded as a JSON object.
    pub scopes: Option<String>,
}

impl OAuth2 {
    pub fn retained_bytes(&self) -> usize {
        self.endpoints.iter().fold(
            self.scopes.as_ref().map_or(0, String::len),
            |n, (_, url)| n.saturating_add(url.len() + 48),
        )
    }
}

/// One security alternative: each scheme name with its credential's family, and whether a
/// kind rule makes the alternative unusable (an API key at a header name that cannot be
/// sent or that the kinds own, or two credentials in one header). A defect disables only
/// the alternative that has it.
#[derive(Default)]
pub(crate) struct Alternative {
    pub schemes: BTreeMap<String, Family>,
    pub deprecated: bool,
    pub groups: Vec<Vec<String>>,
    /// Where its credentials go: each location and the name compared there (a header name
    /// in lowercase).
    pub fields: BTreeSet<(&'static str, String)>,
    /// Facts for each OAuth or OpenID Connect credential, before server election.
    pub oauth2: BTreeMap<String, OAuth2>,
    pub descriptions: BTreeMap<String, String>,
    pub defective: bool,
    pub defects: Vec<crate::analysis::Defect>,
    /// Whether it names a scheme the kinds exclude, which makes it unusable (OA31-098).
    pub excluded: bool,
    /// Whether it names a `mutualTLS` scheme, which makes it unusable here, since this
    /// implementation holds no client certificate (OA31-098). Once the source is analyzed,
    /// such an alternative is also [`Self::defective`].
    pub certificate: bool,
}

/// Field names only. No input values are retained for a later challenge.
#[derive(Default)]
pub(crate) struct SuppliedFields {
    pub keys: BTreeSet<String>,
    pub query: BTreeSet<String>,
}
/// What security is selected for: the target, the checked context, where the request goes,
/// the server fields this attempt applied, which a challenge asks for again, the query
/// names only the input's values emit, empty when there is no input, and what the client
/// counts of the call's values so far, the base URL included ([`Totals`]).
pub(crate) struct Selection<'a> {
    pub profile: &'a Profile,
    pub supplied: &'a Supplied<'a>,
    pub destination: &'a Destination,
    pub server: Option<&'a str>,
    pub emitted: &'a SuppliedFields,
    pub totals: Totals,
}

/// The target's alternatives, in document order: each distinct scheme set
/// once, at its first index, and the anonymous alternative when the target declares no
/// security. `None` as the index means no alternative is elected in the client. The
/// distinct sets were found once when the source was analyzed, so a call reads each once.
fn alternatives(profile: &Profile) -> Vec<(Vec<&str>, Option<usize>)> {
    if profile.security.is_empty() {
        return vec![(vec![], None)];
    }
    profile
        .distinct
        .iter()
        .map(|&index| {
            #[cfg(test)]
            EXAMINED.with(|e| e.set(e.get() + 1));
            let names = profile.security[index]
                .schemes
                .keys()
                .map(String::as_str)
                .collect();
            (names, Some(index))
        })
        .collect()
}
/// Each distinct scheme set's first alternative, in document order
/// (OA31-097: alternatives with the same set of names are one).
pub(crate) fn distinct(security: &[Alternative]) -> Vec<usize> {
    let mut seen = BTreeSet::new();
    security
        .iter()
        .enumerate()
        .filter_map(|(index, alternative)| {
            let names: Vec<_> = alternative.schemes.keys().collect();
            seen.insert(names).then_some(index)
        })
        .collect()
}
/// The query name a credential of the alternative at `index` would share with a name only
/// the input's values emit, when one would: a query API key named like an exploded object's
/// member. Such a request cannot be sent (OA31-099); the name comes from the document and
/// the members from the input, so no credential is needed to know it.
fn collision<'p>(profile: &'p Profile, index: usize, emitted: &SuppliedFields) -> Option<&'p str> {
    if emitted.query.is_empty() {
        return None;
    }
    profile.security[index]
        .fields
        .iter()
        .find(|(location, name)| {
            *location == "query"
                && emitted.query.contains(name.as_str())
                && !profile.shared_keys.contains_key(&(*location, name.clone()))
        })
        .map(|(_, name)| name.as_str())
}
/// The refusal of a request whose elected alternative's credential goes in the query
/// `name`, which the input's values also emit (OA31-099).
pub(crate) fn credential_collision(name: &str) -> Stop {
    refused_because(
        "credential-collision",
        Message::from(concat!(
            "A credential of the elected security alternative goes in ",
            "the query ",
        ))
        .value(quoted(name))
        .fixed(concat!(
            ", which a member of an exploded form parameter in the ",
            "request also names, so the request cannot be sent ",
            "(OA31-099); rename that member, or elect another ",
            "alternative with context security.",
        )),
        crate::Remedy::context("/security").stated(),
    )
}

/// Whether the alternative a context's `security` names, by its exact scheme set, would
/// share a name only the input's values emit. Election never depends on the input, so this
/// is decided before the server is elected or any credential asked for: every destination
/// at which that alternative is elected refuses the request (OA31-099), and a refusal may
/// come at any point before sending (OA31-006). An alternative a kind rule disables is not
/// elected, and the call goes on to ask for another.
pub(crate) fn named_collides(
    profile: &Profile,
    supplied: &Supplied<'_>,
    emitted: &SuppliedFields,
) -> Result<(), Stop> {
    let Some(set) = &supplied.security else {
        return Ok(());
    };
    if emitted.query.is_empty() {
        return Ok(());
    }
    for (names, index) in alternatives(profile) {
        if let Some(i) = index
            && !profile.security[i].defective
            && names.len() == set.len()
            && names.iter().eq(set.iter())
            && let Some(name) = collision(profile, i, emitted)
        {
            return Err(credential_collision(name));
        }
    }
    Ok(())
}

/// Whether an alternative can be used at the destination: one no kind rule disables, and
/// one needing a bearer token only at an `https` or guaranteed direct loopback origin.
fn usable(
    profile: &Profile,
    index: Option<usize>,
    destination: &Destination,
    options: &Options,
) -> bool {
    let bearer_allowed = destination.canonical.starts_with("https:")
        || (destination.secure
            && match &options.direct_loopback {
                DirectLoopback::None => false,
                DirectLoopback::Origins(origins) => origins.contains(&destination.canonical),
                DirectLoopback::Every => true,
            });
    index.is_none_or(|i| {
        let alternative = &profile.security[i];
        !alternative.defective
            && (bearer_allowed
                || alternative
                    .schemes
                    .values()
                    .all(|family| *family != Family::Bearer))
    })
}

/// Why no alternative is usable at a destination, once analysis left some usable: a kind
/// rule disables each alternative that has a defect, and each left needs a bearer token,
/// which goes only to an `https` origin or a loopback host.
const UNUSABLE: &str = "No security alternative of the operation is usable at the destination: each one a kind rule leaves usable needs a bearer token, which requires HTTPS or a connection guaranteed to go directly to a loopback address with no proxy (OA31-098, OA31-102).";
const UNMATCHED: &str =
    "The supplied security set names none of the operation's usable security alternatives for ";
const MISSING: &str = "Supply the credentials of one of the operation's security alternatives for ";
const SELECT: &str = "Credentials for this destination satisfy several of the operation's security alternatives; choose one for ";
const CHOSEN: &str = "Supply the credentials of the chosen security alternative for ";
const REJECTED: &str = "The request was not authorized; supply the credentials of one of the operation's security alternatives for ";

/// The alternative a request is sent under: its index in the client, `None` when no
/// alternative is elected there, and each credential it supplies, released to the
/// destination origin alone.
pub(crate) struct Selected<'p> {
    index: Option<usize>,
    credentials: Vec<(&'p str, Credential)>,
}

impl Selected<'_> {
    pub fn apply(self, mut input: RequestBuilder) -> RequestBuilder {
        if let Some(index) = self.index {
            input = input.security(index);
        }
        for (name, credential) in self.credentials {
            input = input.credential(name, credential);
        }
        input
    }
}

/// Elect an alternative and read its credentials, or the challenge or refusal the kinds give
/// instead, without a request: what a call applies, and what a preflight predicts.
pub(crate) fn select<'p>(
    selection: Selection<'p>,
    options: &Options,
    work: &dyn WorkControl,
) -> Result<Selected<'p>, Stop> {
    let Selection {
        profile,
        supplied,
        destination,
        server,
        emitted,
        totals,
    } = selection;
    let entry = supplied.credentials_for(&destination.canonical);
    let credential = |name: &str| entry.and_then(|e| e.get(name));
    let required: BTreeSet<&str> = profile
        .required()
        .flat_map(|(loc, name)| {
            profile
                .shared_keys
                .get(&(loc, name.to_owned()))
                .into_iter()
                .flatten()
                .map(String::as_str)
        })
        .collect();
    let groups = |i: usize| profile.security[i].groups.iter();
    let supplied_group = |g: &[String]| g.iter().any(|n| emitted.keys.contains(n));
    let alternatives = alternatives(profile);
    // The client counts each credential's scheme name, its value and the origin it is
    // released to with the call's other values against `document_bytes`. The names and the
    // origin are known before any credential is asked for, and so is each value context
    // already holds for the destination, so a challenge every answer to which the client
    // would refuse is a refusal instead: what the one alternative asked for adds, or the
    // least any of several offered adds. Only a value the answer supplies is unknown until
    // the answer.
    let adds = |index: Option<usize>| {
        index.map_or(0, |i| {
            profile.security[i]
                .schemes
                .iter()
                .fold(0usize, |n, (name, family)| {
                    n.saturating_add(name.len())
                        .saturating_add(destination.client.len())
                        .saturating_add(credential(name).map_or(0, |v| family.counted(v)))
                })
        })
    };
    let check_totals = |added: usize| {
        let mut totals = totals;
        totals.text(added);
        totals.check(&options.limits)
    };
    // A credential for the destination that is not in its scheme's form refuses, rather
    // than counting as absent and letting another alternative run.
    if let Some(entry) = entry {
        for alternative in &profile.security {
            for (name, family) in &alternative.schemes {
                if work.is_cancelled() {
                    return Err(InvocationError::cancelled().into());
                }
                if !emitted.keys.contains(name)
                    && entry.get(name).is_some_and(|v| !family.in_form(v))
                {
                    return Err(refused_because(
                        "credential-form-invalid",
                        Message::from("The credential context gives for the security scheme ")
                            .value(quoted(name))
                            .fixed(" at ")
                            .value(quoted(&destination.canonical))
                            .fixed(" is not in its scheme's form, ")
                            .fixed(family.form())
                            .fixed(" (OA31-101, OA31-127)."),
                        crate::Remedy::context(credential_pointer(&destination.canonical, name)),
                    ));
                }
            }
        }
    }
    let offer = |message: &str, reason: Option<Message>| {
        let usable: Vec<_> = alternatives
            .iter()
            .filter(|(_, index)| usable(profile, *index, destination, options))
            .collect();
        if usable.is_empty() {
            return refused_because(
                "security-unusable",
                reason.unwrap_or_else(|| UNUSABLE.into()),
                crate::Remedy::description("/security"),
            );
        }
        if let Err(stop) = check_totals(
            usable
                .iter()
                .map(|(_, index)| adds(*index))
                .min()
                .unwrap_or(0),
        ) {
            return stop;
        }
        offered(challenge(
            message,
            &usable,
            emitted,
            profile,
            (destination, server),
            options,
            work,
        ))
    };
    let implicit = |i: Option<usize>| {
        usable(profile, i, destination, options)
            && i.is_none_or(|i| !profile.security[i].deprecated)
    };
    let chosen = match &supplied.security {
        // A supplied set wins when it names a usable alternative.
        Some(set) => {
            let chosen = alternatives
                .iter()
                .find(|(names, _)| names.iter().eq(set.iter()))
                .ok_or_else(|| offer(UNMATCHED, None))?;
            if !usable(profile, chosen.1, destination, options) {
                let alternative = &profile.security[chosen.1.expect("anonymous is usable")];
                let reason = if alternative.defects.is_empty() {
                    "its bearer token requires HTTPS or a guaranteed direct loopback connection (OA31-102)".into()
                } else {
                    Message::join(
                        alternative
                            .defects
                            .iter()
                            .map(crate::analysis::Defect::phrase),
                        ", and ",
                    )
                };
                let reason = Message::from("The chosen security alternative is unusable because ")
                    .part(&reason)
                    .fixed(".");
                return Err(offer(
                    &format!("{reason} Choose a usable alternative for "),
                    Some(reason),
                ));
            }
            chosen
        }
        None if let Some(one) = alternatives.iter().find(|(names, i)| {
            !names.is_empty()
                && usable(profile, *i, destination, options)
                && i.is_some_and(|i| {
                    groups(i).all(|g| {
                        supplied_group(g) || g.iter().any(|n| required.contains(n.as_str()))
                    })
                })
        }) =>
        {
            one
        }
        None => {
            let mut satisfied = alternatives.iter().filter(|(names, index)| {
                !names.is_empty()
                    && implicit(*index)
                    && index.is_some_and(|i| {
                        groups(i).all(|g| {
                            supplied_group(g) || g.iter().any(|name| credential(name).is_some())
                        })
                    })
            });
            match (satisfied.next(), satisfied.next()) {
                (Some(_), Some(_)) => return Err(offer(SELECT, None)),
                (Some(one), None) => one,
                (None, _) => alternatives
                    .iter()
                    .find(|(names, _)| names.is_empty())
                    .ok_or_else(|| offer(MISSING, None))?,
            }
        }
    };
    let (names, index) = chosen;
    let mut selected = Selected {
        index: *index,
        credentials: Vec::new(),
    };
    // Required parameters keep their API-key source even under an anonymous or unrelated election.
    let mut extra = Vec::new();
    for (location, name) in profile.required() {
        let Some(keys) = profile.shared_keys.get(&(location, name.to_owned())) else {
            continue;
        };
        if keys.iter().any(|k| emitted.keys.contains(k)) {
            continue;
        }
        if index.is_some_and(|i| {
            keys.iter()
                .any(|k| profile.security[i].schemes.contains_key(k) && credential(k).is_some())
        }) {
            continue;
        }
        let mut found = false;
        for key in keys {
            if let Some(v) = credential(key) {
                found = true;
                let val = selected_credential(Family::Key(location), key, Some(v), destination)?;
                extra.push((key.as_str(), val));
            }
        }
        if !found
            && !index.is_some_and(|i| {
                keys.iter()
                    .any(|k| profile.security[i].schemes.contains_key(k))
            })
        {
            return Err(offered(challenge(
                CHOSEN,
                &[chosen],
                emitted,
                profile,
                (destination, server),
                options,
                work,
            )));
        }
    }
    selected.credentials.extend(extra);
    let Some(index) = index.filter(|_| !names.is_empty()) else {
        return Ok(selected);
    };
    // Preserve election: a chosen credentialed alternative cannot be sent on TRACE.
    if profile.trace {
        return Err(refused_because(
            crate::analysis::TRACE_UNSENDABLE,
            Message::from("The security alternative elected, ")
                .part(&Message::list(names.iter().map(|n| quoted(n)), " and "))
                .fixed(concat!(
                    ", needs a credential, and a TRACE request carries none ",
                    "(OA31-109); elect the anonymous alternative with context ",
                    "security [] where the operation declares one.",
                )),
            crate::Remedy::context("/security").stated(),
        ));
    }
    let alternative = &profile.security[index].schemes;
    // The elected alternative's credentials sharing a name only the input emits make the
    // request one that cannot be sent, before any credential is asked for.
    if let Some(name) = collision(profile, index, emitted) {
        return Err(credential_collision(name));
    }
    if !groups(index).all(|g| {
        supplied_group(g)
            || g.iter().any(|name| credential(name).is_some())
            || profile.required().any(|(loc, name)| {
                profile
                    .shared_keys
                    .get(&(loc, name.into()))
                    .is_some_and(|keys| {
                        keys.iter().any(|k| g.contains(k))
                            && keys.iter().any(|k| credential(k).is_some())
                    })
            })
    }) {
        check_totals(adds(Some(index)))?;
        let one = [chosen];
        return Err(offered(challenge(
            CHOSEN,
            &one,
            emitted,
            profile,
            (destination, server),
            options,
            work,
        )));
    }
    // Every value is in context, so the totals are known before the client is given them,
    // and a preflight predicts the refusal every call meets.
    check_totals(adds(Some(index)))?;
    for (name, family) in alternative {
        if emitted.keys.contains(name) || credential(name).is_none() {
            continue;
        }
        let value = selected_credential(*family, name, credential(name), destination)?;
        selected.credentials.push((name.as_str(), value));
    }
    Ok(selected)
}

fn selected_credential(
    family: Family,
    name: &str,
    value: Option<JsonRef<'_>>,
    destination: &Destination,
) -> Result<Credential, Stop> {
    let value = value.ok_or_else(|| {
        refused_because(
            "credential-absent",
            Message::from("Context holds no credential for the security scheme ")
                .value(quoted(name))
                .fixed(" at the destination."),
            crate::Remedy::context(credential_pointer(&destination.canonical, name)),
        )
    })?;
    // The client releases the credential to the destination origin alone, and checks
    // the actual request target against it.
    let origins = vec![destination.client.clone()];
    family.credential(value, origins).ok_or_else(|| {
        refused_because(
            "credential-unsendable",
            Message::from("The credential context gives for the security scheme ")
                .value(quoted(name))
                .fixed(" cannot be sent: ")
                .fixed(family.unsendable())
                .fixed(" (OA31-101)."),
            crate::Remedy::context(credential_pointer(&destination.canonical, name)),
        )
    })
}

pub(crate) fn credential_pointer(origin: &str, scheme: &str) -> String {
    format!(
        "/credentials/{}/{}",
        crate::request::pointer_token(origin),
        crate::request::pointer_token(scheme)
    )
}

/// Whether a final 401 to the first request asks for credentials: the target has a usable
/// alternative that needs credentials at the destination.
pub(crate) fn reauthentication_options(
    profile: &Profile,
    destination: &Destination,
    options: &Options,
    emitted: &SuppliedFields,
    supplied: &Supplied<'_>,
) -> Vec<usize> {
    profile
        .distinct
        .iter()
        .copied()
        .filter(|&i| {
            let alternative = &profile.security[i];
            !alternative.schemes.is_empty()
                && (!alternative.deprecated
                    || supplied.security.as_ref().is_some_and(|names| {
                        alternative
                            .schemes
                            .keys()
                            .map(String::as_str)
                            .eq(names.iter().copied())
                    }))
                && usable(profile, Some(i), destination, options)
                && alternative
                    .groups
                    .iter()
                    .any(|g| g.iter().all(|k| !emitted.keys.contains(k)))
        })
        .collect()
}

/// The challenge a first-request 401 completes with: the usable alternatives that need
/// credentials, each with its credentials for the destination origin. It carries nothing
/// from the response.
pub(crate) fn rejected(
    profile: &Profile,
    indices: &[usize],
    emitted: &SuppliedFields,
    destination: &Destination,
    server: Option<&str>,
    options: &Options,
    work: &dyn WorkControl,
) -> InvocationError {
    let alternatives: Vec<_> = indices
        .iter()
        .map(|&i| {
            (
                profile.security[i]
                    .schemes
                    .keys()
                    .map(String::as_str)
                    .collect(),
                Some(i),
            )
        })
        .collect();
    let offered: Vec<_> = alternatives.iter().collect();
    challenge(
        REJECTED,
        &offered,
        emitted,
        profile,
        (destination, server),
        options,
        work,
    )
    .unwrap_or_else(|refusal| refusal)
}

/// A challenge offering `alternatives`, each with everything the next attempt needs to use
/// it: its exact `security` set and every credential it names under the destination
/// origin. The server fields applied are required beside them.
fn challenge(
    message: &str,
    alternatives: &[&(Vec<&str>, Option<usize>)],
    emitted: &SuppliedFields,
    profile: &Profile,
    target: (&Destination, Option<&str>),
    options: &Options,
    work: &dyn WorkControl,
) -> Result<InvocationError, InvocationError> {
    let (destination, server) = target;
    let message = format!("{message}{}.", destination.canonical);
    let mut challenge = Challenge::new(
        &message,
        crate::Remedy::context("/security").stated(),
        server,
        alternatives.len(),
        options.result_bytes,
    )?;
    for (names, index) in alternatives {
        if work.is_cancelled() {
            return Err(InvocationError::cancelled());
        }
        let mut groups: Vec<(&[String], &Alternative)> = Vec::new();
        if let Some(index) = index {
            let alt = &profile.security[*index];
            groups.extend(alt.groups.iter().map(|g| (g.as_slice(), alt)));
        }
        for (location, name) in profile.required() {
            let Some(keys) = profile.shared_keys.get(&(location, name.into())) else {
                continue;
            };
            if !groups
                .iter()
                .any(|(group, _)| group.iter().any(|n| keys.contains(n)))
                && let Some(alt) = profile
                    .security
                    .iter()
                    .find(|a| a.schemes.contains_key(&keys[0]))
            {
                groups.push((keys.as_slice(), alt));
            }
        }
        let schemes: Vec<_> = groups
            .iter()
            .filter(|(g, _)| !g.iter().any(|n| emitted.keys.contains(n)))
            .map(|(group, alt)| {
                let name = group
                    .iter()
                    .find(|n| {
                        alt.oauth2
                            .get(*n)
                            .is_some_and(|f| f.endpoints.iter().any(|(key, _)| *key == "tokenUrl"))
                    })
                    .unwrap_or(&group[0]);
                let family = &alt.schemes[name];
                (
                    name.as_str(),
                    Secret {
                        aliases: group,
                        description: alt
                            .descriptions
                            .get(name)
                            .map_or(family.description(), String::as_str),
                        basic: *family == Family::Basic,
                        oauth2: alt
                            .oauth2
                            .get(name)
                            .map(|facts| (facts, destination.base.as_str())),
                    },
                )
            })
            .collect();
        let title = if names.is_empty() {
            "No credentials".to_owned()
        } else {
            names.join(" and ")
        };
        challenge.branch(
            &title,
            names,
            Some(Credentials {
                origin: &destination.canonical,
                schemes: &schemes,
            }),
        )?;
    }
    challenge.finish()
}

#[cfg(test)]
thread_local! {
    /// Scheme sets a call examines to list the alternatives.
    static EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, analysis};
    use openbindings::JsonValue;

    #[test]
    fn an_absent_selected_credential_marks_the_scheme_name() {
        let Err(Stop::Refused(why)) = selected_credential(
            Family::Bearer,
            "clé",
            None,
            &Destination::of("https://example.test".into()).unwrap(),
        ) else {
            panic!("expected credential refusal")
        };
        assert_eq!(why.code(), "credential-absent");
        assert_eq!(
            crate::test_reason::refusal_values(&why),
            [r#""clé""#, "/credentials/https:~1~1example.test/clé"]
        );
    }

    #[test]
    fn a_call_lists_the_alternatives_in_linear_work() {
        const N: usize = 2000;
        let schemes: serde_json_compat::Map<_, _> = (0..N)
            .map(|i| {
                (
                    format!("s{i}"),
                    serde_json_compat::json!({"type": "http", "scheme": "bearer"}),
                )
            })
            .collect();
        let security: Vec<_> = (0..N)
            .map(|i| serde_json_compat::json!({format!("s{i}"): []}))
            .collect();
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "Alternatives", "version": "1"},
            "servers": [{"url": "https://a.test"}],
            "components": {"securitySchemes": schemes},
            "security": security,
            "paths": {"/x": {"get": {"responses": {"204": {"description": "empty"}}}}}
        });
        let data =
            JsonValue::parse(serde_json_compat::json!({"document": document}).to_string()).unwrap();
        let control = std::sync::atomic::AtomicBool::new(false);
        let prepared = analysis::prepare(
            Kind::OpenApi31,
            &data,
            &crate::Options::default(),
            &control,
            &dynamic_openapi_client::Cancellation::default(),
        )
        .unwrap();
        let profile = prepared
            .unit("/x", "get")
            .unwrap()
            .1
            .profile
            .as_ref()
            .unwrap();
        EXAMINED.with(|e| e.set(0));
        let listed = alternatives(profile);
        assert_eq!(listed.len(), N);
        let examined = EXAMINED.with(std::cell::Cell::get);
        assert!(
            examined <= N,
            "{examined} scheme sets examined for {N} alternatives"
        );
    }
}
