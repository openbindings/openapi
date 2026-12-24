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
//! held for any login and an anonymous alternative exists, the request uses it. In other cases
//! the caller chooses, as it does while a login's document is not supplied. Under OpenAPI
//! 3.2 no other alternative then supplies or renews credentials.
use crate::Message;
use crate::{
    DirectLoopback, Kind, Options,
    analysis::Profile,
    challenge::{Challenge, Credentials, Secret, established, offered},
    context::{Destination, Supplied},
    request::Totals,
    stop::{Stop, refused_because},
};
use dynamic_openapi_client::{Credential, RequestBuilder};
use openbindings::{JsonRef, WorkControl};
use openbindings_invocation::InvocationError;
use std::borrow::Cow;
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
            Self::Certificate => "absent, because the host presents the client certificate",
            _ => "a string",
        }
    }
    /// Why a credential in this family's form may still be one that cannot be sent, as a
    /// refusal says it (OA31-101).
    fn unsendable(self) -> &'static str {
        match self {
            Self::Bearer => "a bearer token must be a b64token",
            Self::Basic => "a user name holds no :, and neither field a control character",
            Self::Key("header") => {
                "an API key in a header is visible US-ASCII, with no space or tab at either end"
            }
            Self::Key("cookie") => "an API key in a cookie must be cookie-octets",
            Self::Key(_) | Self::Excluded | Self::Certificate | Self::Undefined => {
                "it cannot be placed where its scheme declares"
            }
        }
    }
    /// Whether a supplied credential is in this family's form: for HTTP Basic, an object of
    /// exactly two members, `username` and `password`, each a string, and a string otherwise.
    /// A string holding an unpaired surrogate does not decode, so it is in no form. Member
    /// names compare decoded, as [`Self::credential`] reads them, so an escaped spelling is
    /// the plain one, and a name repeated in either spelling leaves the other absent. An
    /// object of any other size is rejected by its member count alone.
    fn in_form(self, value: JsonRef<'_>) -> bool {
        match self {
            Self::Basic => {
                value.members().is_some_and(|members| members.len() == 2)
                    && ["username", "password"]
                        .into_iter()
                        .all(|name| value.get(name).is_some_and(|v| v.as_str().is_some()))
            }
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
                        n.saturating_add(nfc.normalize(&text).len())
                    })
            }
            Self::Excluded | Self::Certificate | Self::Undefined => 0,
            _ => value.as_str().map_or(0, |text| text.len()),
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
            let username = composed(&nfc, value.get("username")?.as_str()?);
            let password = composed(&nfc, value.get("password")?.as_str()?);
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
            Self::Key(_) => Credential::api_key(&*value, origins),
            Self::Excluded | Self::Certificate | Self::Undefined => return None,
            _ => Credential::bearer(&*value, origins),
        })
    }
}
/// `text` in Unicode Normalization Form C: `text` itself, borrowed or owned, when it already
/// is, so a composed value is never copied to be normalized.
fn composed<'t>(
    nfc: &icu_normalizer::ComposingNormalizerBorrowed<'_>,
    text: Cow<'t, str>,
) -> Cow<'t, str> {
    if nfc.is_normalized(&text) {
        text
    } else {
        Cow::Owned(nfc.normalize(&text).into_owned())
    }
}
/// What a credential several OAuth or OpenID Connect schemes share says when no one
/// sign-in is established for them.
const UNESTABLISHED: &str = "No single sign-in is established for these permissions. Use a credential that covers them all or contact the service administrator.";

/// OAuth endpoint references are relative to the server elected for this call. A key's
/// first reference is the annotation's; any later one under it is another scheme's that
/// must resolve to the same URL ([`crate::challenge::established`]).
pub(crate) struct OAuth2 {
    pub endpoints: Vec<(&'static str, String)>,
    /// The requested scopes and their descriptions, already encoded as a JSON object, one
    /// text every scheme a credential satisfies shares.
    pub scopes: Option<std::sync::Arc<str>>,
}

impl OAuth2 {
    /// Each entry charges its scopes in full, shared or not.
    pub fn retained_bytes(&self) -> usize {
        self.scopes.as_deref().map_or(0, str::len)
            + crate::analysis::kept(self.endpoints.iter().map(|(_, url)| url), 48)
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
    /// Whether unsupplied documents alone make it unusable (OA31-100): with them it might
    /// be the login that is meant.
    pub unavailable: bool,
}

impl Alternative {
    fn elected(&self, supplied: &Supplied<'_>) -> bool {
        supplied.security.as_ref().is_some_and(|names| {
            self.schemes
                .keys()
                .map(String::as_str)
                .eq(names.iter().map(|name| &**name))
        })
    }
}

/// What the request already supplies, without retaining its values.
pub(crate) struct SuppliedFields {
    pub keys: BTreeSet<String>,
    pub json_query: bool,
    /// Whether a Swagger 2.0 `Authorization` parameter has a value, which supplies the field
    /// that basic and OAuth 2 credentials take (OA20-038).
    pub authorization: bool,
}

impl SuppliedFields {
    fn excludes(&self, alternative: &Alternative) -> bool {
        self.json_query
            && alternative
                .schemes
                .values()
                .any(|family| *family == Family::Key("query"))
    }
}
/// What security is selected for: the target, the checked context, where the request goes,
/// the server fields this attempt applied, which a challenge asks for again, the supplied
/// credential fields, and what the client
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
/// Whether only an unsupplied document keeps some alternative from being used, so nothing
/// but context elects one (OA31-100). An alternative that is unusable anyway does not count.
fn partial(
    profile: &Profile,
    emitted: &SuppliedFields,
    destination: &Destination,
    options: &Options,
) -> bool {
    profile
        .security
        .iter()
        .any(|a| a.unavailable && reachable(a, emitted, destination, options))
}

/// Whether [`partial`] also confines the call to the elected alternative's credentials, as
/// OpenAPI 3.2 has it (OA32-033).
fn confined(
    profile: &Profile,
    emitted: &SuppliedFields,
    destination: &Destination,
    options: &Options,
) -> bool {
    profile.kind == Kind::OpenApi32 && partial(profile, emitted, destination, options)
}

/// Whether an alternative can be used at the destination: one no kind rule disables, and
/// one needing a bearer token only at an `https` or guaranteed direct loopback origin.
fn usable(
    profile: &Profile,
    index: Option<usize>,
    emitted: &SuppliedFields,
    destination: &Destination,
    options: &Options,
) -> bool {
    index.is_none_or(|i| {
        let alternative = &profile.security[i];
        !alternative.defective && reachable(alternative, emitted, destination, options)
    })
}

/// Whether a bearer token may be sent to the destination (OA31-102).
fn bearer_allowed(destination: &Destination, options: &Options) -> bool {
    destination.canonical.starts_with("https:")
        || (destination.secure
            && match &options.direct_loopback {
                DirectLoopback::None => false,
                DirectLoopback::Origins(origins) => origins.contains(&destination.canonical),
                DirectLoopback::Every => true,
            })
}

/// Whether the destination and the request leave room for the credentials `alternative` is
/// known to need.
fn reachable(
    alternative: &Alternative,
    emitted: &SuppliedFields,
    destination: &Destination,
    options: &Options,
) -> bool {
    !emitted.excludes(alternative)
        && (bearer_allowed(destination, options)
            || alternative
                .schemes
                .values()
                .all(|family| *family != Family::Bearer))
}

const QUERY_OCCUPIED: &str = "The JSON value occupies the entire query. No usable security alternative remains without appending a query API key (OA32-014, OA31-100).";
const UNUSABLE: &str = "Every usable security alternative needs a bearer token, which requires HTTPS or a direct loopback connection (OA31-098, OA31-102).";
const UNMATCHED: &str = "The supplied security set names no usable security alternative for ";
const MISSING: &str = "Supply the credentials of one security alternative for ";
const SELECT: &str = "The credentials satisfy several security alternatives. Choose one for ";
const HELD: &str = "The credentials satisfy one of several security alternatives. Choose one for ";
const UNAVAILABLE: &str =
    "The document of one security scheme is not supplied. Choose a security alternative for ";
const INCOMPLETE: &str =
    "The credentials held satisfy no usable security alternative. Choose one for ";
const CHOSEN: &str = "Supply the credentials of the chosen security alternative for ";
const REJECTED: &str =
    "The request was not authorized. Supply the credentials of one security alternative for ";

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
    let partial = partial(profile, emitted, destination, options);
    let confined = partial && profile.kind == Kind::OpenApi32;
    let credential = |name: &str| {
        if confined
            && !supplied
                .security
                .as_ref()
                .is_some_and(|names| names.contains(name))
        {
            return None;
        }
        entry.and_then(|e| e.get(name))
    };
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
                        message!(
                            "The credential for the security scheme {:?} at {:?} must be {} (OA31-101, OA31-127).",
                            name,
                            destination.canonical,
                            Message::from(family.form())
                        ),
                        crate::Remedy::context(credential_pointer(&destination.canonical, name)),
                    ));
                }
            }
        }
    }
    let offer = |message: &str, reason: Option<Message>| {
        let usable: Vec<_> = alternatives
            .iter()
            .filter(|(_, index)| usable(profile, *index, emitted, destination, options))
            .collect();
        if usable.is_empty() {
            return refused_because(
                "security-unusable",
                reason.unwrap_or_else(|| {
                    if profile
                        .security
                        .iter()
                        .any(|a| !a.defective && emitted.excludes(a))
                    {
                        QUERY_OCCUPIED.into()
                    } else {
                        UNUSABLE.into()
                    }
                }),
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
        usable(profile, i, emitted, destination, options)
            && i.is_none_or(|i| !profile.security[i].deprecated)
    };
    let chosen = match &supplied.security {
        // A supplied set wins when it names a usable alternative.
        Some(set) => {
            let chosen = alternatives
                .iter()
                .find(|(names, _)| names.iter().copied().eq(set.iter().map(|name| &**name)))
                .ok_or_else(|| offer(UNMATCHED, None))?;
            if !usable(profile, chosen.1, emitted, destination, options) {
                let alternative = &profile.security[chosen.1.expect("anonymous is usable")];
                let reason = alternative.defects.first().map_or_else(
                    || {
                        if emitted.excludes(alternative) {
                            "its query API key cannot be appended to a JSON query (OA32-014)".into()
                        } else {
                            "its bearer token requires HTTPS or a direct loopback connection (OA31-102)".into()
                        }
                    },
                    crate::analysis::Defect::phrase,
                );
                let reason = message!(
                    "The chosen security alternative is unusable because {}.",
                    reason
                );
                return Err(offer(
                    &format!("{reason} Choose a usable alternative for "),
                    Some(reason),
                ));
            }
            chosen
        }
        // The missing document may describe the login that is meant, so nothing but context
        // chooses among the rest (OA31-100, OA32-033).
        None if partial => return Err(offer(UNAVAILABLE, None)),
        None if let Some(one) = alternatives.iter().find(|(names, i)| {
            !names.is_empty()
                && usable(profile, *i, emitted, destination, options)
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
                // Different logins can act as different identities, so holding the
                // credentials of one of several does not choose it (OA31-100).
                (Some(one), None) => {
                    let credentialed = alternatives
                        .iter()
                        .filter(|(names, index)| !names.is_empty() && implicit(*index));
                    if credentialed.count() > 1 {
                        return Err(offer(HELD, None));
                    }
                    one
                }
                (None, _) => {
                    let anonymous = alternatives
                        .iter()
                        .find(|(names, _)| names.is_empty())
                        .ok_or_else(|| offer(MISSING, None))?;
                    // An `Authorization` parameter that supplies a whole login elects it, and
                    // adds nothing to the request, which is then the anonymous one's.
                    let named = |g: &[String], i: usize| {
                        emitted.authorization
                            && g.iter().any(|name| {
                                matches!(
                                    profile.security[i].schemes.get(name),
                                    Some(Family::Basic | Family::Bearer)
                                )
                            })
                    };
                    let whole = alternatives.iter().any(|(names, index)| {
                        !names.is_empty()
                            && usable(profile, *index, emitted, destination, options)
                            && index.is_some_and(|i| {
                                groups(i).all(|g| supplied_group(g) || named(g, i))
                            })
                    });
                    let in_part = (0..profile.security.len())
                        .any(|i| !whole && groups(i).any(|g| named(g, i)));
                    // A credential held for any login, a usable one or not, shows that a
                    // login may be meant. Going on without one would hide that (OA31-100).
                    let configured = profile
                        .security
                        .iter()
                        .flat_map(|alternative| alternative.schemes.keys())
                        .any(|name| {
                            emitted.keys.contains(name)
                                || required.contains(name.as_str())
                                || credential(name).is_some()
                        });
                    if configured || in_part {
                        return Err(offer(INCOMPLETE, None));
                    }
                    anonymous
                }
            }
        }
    };
    let (names, index) = chosen;
    let mut selected = Selected {
        index: *index,
        credentials: Vec::new(),
    };
    // Under OpenAPI 3.2 only the elected alternative's credentials fill a required parameter
    // while a login's document is missing (OA32-033).
    let mut extra = Vec::new();
    for (location, name) in profile.required().filter(|_| !confined) {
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
                // Only an API key's scheme, or a Swagger 2.0 login's, shares a parameter's field.
                let family = (profile.security.iter()).find_map(|a| a.schemes.get(key).copied());
                let family = family.unwrap_or(Family::Key(location));
                if family == Family::Bearer && !bearer_allowed(destination, options) {
                    return Err(refused_because(
                        "security-unusable",
                        UNUSABLE.into(),
                        crate::Remedy::description("/security"),
                    ));
                }
                let val = selected_credential(family, key, Some(v), destination)?;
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
            message!(
                "The security alternative {} needs a credential, which a TRACE request cannot carry (OA31-109).",
                Message::list(names)
            ),
            crate::Remedy::context("/security"),
        ));
    }
    let alternative = &profile.security[index].schemes;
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
            message!(
                "Context holds no credential for the security scheme {:?} at the destination.",
                name
            ),
            crate::Remedy::context(credential_pointer(&destination.canonical, name)),
        )
    })?;
    // The client releases the credential to the destination origin alone, and checks
    // the actual request target against it.
    let origins = vec![destination.client.clone()];
    family.credential(value, origins).ok_or_else(|| {
        refused_because(
            "credential-unsendable",
            message!(
                "The credential for the security scheme {:?} cannot be sent: {} (OA31-101).",
                name,
                Message::from(family.unsendable())
            ),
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
    let confined = confined(profile, emitted, destination, options);
    profile
        .distinct
        .iter()
        .copied()
        .filter(|&i| {
            let alternative = &profile.security[i];
            !alternative.schemes.is_empty()
                && ((!alternative.deprecated && !confined) || alternative.elected(supplied))
                && usable(profile, Some(i), emitted, destination, options)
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
    let confined = confined(profile, emitted, destination, options);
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
        for (location, name) in profile.required().filter(|_| !confined) {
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
                let token = group.iter().find(|n| {
                    alt.oauth2
                        .get(*n)
                        .is_some_and(|f| f.endpoints.iter().any(|(key, _)| *key == "tokenUrl"))
                });
                // Several OAuth or OpenID Connect schemes share this credential: without one
                // sign-in at the elected server, each alias keeps the scopes alone.
                let unestablished = (group.iter())
                    .filter(|n| alt.oauth2.contains_key(*n))
                    .nth(1)
                    .is_some()
                    && !token.is_some_and(|n| established(&alt.oauth2[n], &destination.base));
                let name = if unestablished {
                    (group.iter())
                        .find(|n| alt.oauth2.get(*n).is_some_and(|f| f.endpoints.is_empty()))
                } else {
                    token
                }
                .unwrap_or(&group[0]);
                let family = &alt.schemes[name];
                (
                    name.as_str(),
                    Secret {
                        aliases: group,
                        description: if unestablished {
                            UNESTABLISHED
                        } else {
                            alt.descriptions
                                .get(name)
                                .map_or(family.description(), String::as_str)
                        },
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

    #[test]
    fn basic_credential_member_names_compare_decoded() {
        // `username` with its `n` escaped, as JSON text spells it.
        const ESCAPED: &str = concat!("user", "\\", "u006eame");
        assert_eq!(ESCAPED.as_bytes(), b"user\x5Cu006eame");
        let in_form = |text: &str| Family::Basic.in_form(JsonValue::parse(text).unwrap().view());
        // Either order, and either spelling of a member name.
        for (case, text) in [
            r#"{"username":"u","password":"p"}"#.to_owned(),
            r#"{"password":"p","username":"u"}"#.to_owned(),
            format!(r#"{{"{ESCAPED}":"u","password":"p"}}"#),
        ]
        .iter()
        .enumerate()
        {
            assert!(in_form(text), "case {case}");
        }
        // A member repeated in either spelling, absent or extra, a value that is no decoded
        // string, and anything but an object.
        for (case, text) in [
            r#"{"username":"u","username":"v"}"#.to_owned(),
            format!(r#"{{"username":"u","{ESCAPED}":"v"}}"#),
            format!(r#"{{"username":"u","{ESCAPED}":"v","password":"p"}}"#),
            r#"{"username":"u"}"#.to_owned(),
            r#"{"username":"u","password":"p","realm":"r"}"#.to_owned(),
            r#"{"username":"u","password":1}"#.to_owned(),
            r#"{"username":"u","password":"\uD800"}"#.to_owned(),
            r#"["u","p"]"#.to_owned(),
        ]
        .iter()
        .enumerate()
        {
            assert!(!in_form(text), "case {case}");
        }
    }
}
