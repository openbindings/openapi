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
//! 3.2 no other alternative then renews credentials.
//!
//! A required parameter that shares a scheme's field needs a value, and that is all it says: it
//! elects no alternative, and without a value of its own it takes only a credential of the
//! elected one. An alternative that would leave it without a value is neither elected without
//! the caller's choice nor offered.
use crate::Message;
use crate::needs::display_uri;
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
                "the header value cannot start or end with space or tab, or contain DEL or an ASCII control character other than tab"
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
    /// Each OAuth scheme's flows that cannot be read. They disable nothing.
    pub unreadable: BTreeMap<String, crate::analysis::UnreadableFlows>,
    pub defective: bool,
    pub defects: Vec<crate::analysis::Defect>,
    /// Whether it names a scheme the kinds exclude, which makes it unusable (OA31-098).
    pub excluded: bool,
    /// Whether it names a scheme that only this implementation cannot use: a `mutualTLS` one,
    /// since it holds no client certificate (OA31-098), or one of a `type` it does not know.
    /// Once the source is analyzed, such an alternative is also [`Self::defective`].
    pub unimplemented: bool,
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
    /// The schemes whose field the request supplies.
    pub keys: BTreeSet<String>,
    /// The schemes whose field the input can still supply, where a preflight does not know it.
    pub open: BTreeSet<String>,
    /// The required parameters without a value that share a scheme's field.
    pub absent: Vec<Absent>,
    pub json_query: bool,
}
/// A required parameter without a value: the schemes that share its field, and how to give it one.
pub(crate) struct Absent {
    pub location: &'static str,
    pub name: String,
    pub schemes: Vec<String>,
    pub remedy: crate::Remedy,
}

impl SuppliedFields {
    fn excludes(&self, alternative: &Alternative) -> bool {
        self.json_query
            && alternative
                .schemes
                .values()
                .any(|family| *family == Family::Key("query"))
    }
    /// The first required parameter that no credential of `alternative` gives a value.
    fn lacking(&self, alternative: Option<&Alternative>) -> Option<&Absent> {
        self.absent.iter().find(|absent| {
            !alternative.is_some_and(|a| absent.schemes.iter().any(|n| a.schemes.contains_key(n)))
        })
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
/// What a challenge says of a supplied set that is no alternative's. A name the operation has
/// no usable login for can be a credential put in the wrong place, and hosts show this message,
/// so such names are only counted.
fn unmatched(
    profile: &Profile,
    set: &BTreeSet<Cow<'_, str>>,
    work: &dyn WorkControl,
) -> Result<String, Stop> {
    let mut logins = BTreeSet::new();
    for alternative in &profile.security {
        for (name, family) in &alternative.schemes {
            if work.is_cancelled() {
                return Err(InvocationError::cancelled().into());
            }
            #[cfg(test)]
            EXAMINED.with(|e| e.set(e.get() + 1));
            if *family != Family::Undefined {
                logins.insert(name.as_str());
            }
        }
    }
    let said = match set.iter().filter(|name| !logins.contains(&***name)).count() {
        0 if set.is_empty() => ", [], names".to_owned(),
        0 => format!(", {}, names", listed(set)),
        1 => " holds 1 name this operation has no usable login for, and names".to_owned(),
        n => format!(" holds {n} names this operation has no usable login for, and names"),
    };
    Ok(format!(
        "The supplied security set{said} no usable security alternative for "
    ))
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
            || (alternative.schemes.iter())
                .all(|(name, family)| *family != Family::Bearer || emitted.keys.contains(name)))
}

/// Whether an alternative that lacks only a route for its bearer token can be used once the
/// input gives the field.
fn may_serve(alternative: &Alternative, emitted: &SuppliedFields) -> bool {
    !alternative.defective
        && !emitted.excludes(alternative)
        && (alternative.schemes.iter()).all(|(name, family)| {
            *family != Family::Bearer || emitted.keys.contains(name) || emitted.open.contains(name)
        })
}

const QUERY_OCCUPIED: &str = "The JSON value occupies the entire query. No usable security alternative remains without appending a query API key (OA32-014, OA31-100).";
const UNUSABLE: &str = "Every usable security alternative needs a bearer token, which requires HTTPS or a direct loopback connection (OA31-098, OA31-102).";
const MISSING: &str = "Supply the credentials of one security alternative for ";
const SELECT: &str = "The credentials satisfy several security alternatives. Choose one for ";
const HELD: &str = "The credentials satisfy one of several security alternatives. Choose one for ";
const UNAVAILABLE: &str =
    "The document of one security scheme is not supplied. Choose a security alternative for ";
const INCOMPLETE: &str =
    "The credentials held do not settle the security alternative. Choose one for ";
const REJECTED: &str =
    "The request was not authorized. Supply the credentials of one security alternative for ";

/// The alternative a request is sent under: its index in the client, `None` when no
/// alternative is elected there, and each credential it supplies, released to the
/// destination origin alone.
pub(crate) struct Selected<'p> {
    index: Option<usize>,
    credentials: Vec<(&'p str, Credential)>,
}

/// Scheme names actually supplied from context to the client. Once a
/// header is prepared, sensitivity alone cannot say who supplied its value.
pub(crate) struct CredentialSources<'p>(BTreeSet<&'p str>);

impl CredentialSources<'_> {
    pub fn supplies(&self, schemes: &[String]) -> bool {
        schemes.iter().any(|name| self.0.contains(name.as_str()))
    }

    pub fn remedy(&self, schemes: &[String], origin: &str) -> Option<crate::Remedy> {
        let mut used = schemes.iter().filter(|name| self.0.contains(name.as_str()));
        let first = used.next()?;
        // Editing one of several equal credentials alone would make them
        // conflict. Point to their common entry at the actual destination.
        let target = if used.any(|name| name != first) {
            format!("/credentials/{}", crate::request::pointer_token(origin))
        } else {
            credential_pointer(origin, first)
        };
        Some(crate::Remedy::context(target))
    }
}

impl<'p> Selected<'p> {
    pub fn credential_sources(&self, profile: &Profile) -> CredentialSources<'p> {
        if profile.shared_keys.is_empty() {
            return CredentialSources(BTreeSet::new());
        }
        CredentialSources(self.credentials.iter().map(|(name, _)| *name).collect())
    }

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

/// The same disagreement can be known before a missing peer is supplied
/// or reported by the client after preparation. Never include the values.
pub(crate) fn credential_collision(first: &str, second: &str) -> Stop {
    refused_because(
        "credential-collision",
        message!(
            "The credentials {:?} and {:?} must hold the same value (OA31-098).",
            display_uri(first),
            display_uri(second)
        ),
        crate::Remedy::context("/credentials"),
    )
}

/// Elect an alternative and read its credentials, or the challenge or refusal the kinds give
/// instead, without a request: what a call applies, and what a preflight predicts.
pub(crate) fn select<'p>(
    selection: Selection<'p>,
    explicit_choice: &mut Option<usize>,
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
    let credential = |name: &str| entry.and_then(|e| e.get(name));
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
                // Replacing a field skips comparison and delivery of its
                // credential (OA31-098), not the context form check (OA31-127).
                if entry.get(name).is_some_and(|v| !family.in_form(v)) {
                    return Err(refused_because(
                        "credential-form-invalid",
                        message!(
                            "The credential for the security scheme {:?} at {:?} must be {} (OA31-101, OA31-127).",
                            display_uri(name),
                            destination.canonical,
                            Message::from(family.form())
                        ),
                        crate::Remedy::context(credential_pointer(&destination.canonical, name)),
                    ));
                }
            }
        }
    }
    let lacking = |index: Option<usize>| emitted.lacking(index.map(|i| &profile.security[i]));
    // What a preflight says where only the input can tell whether a call goes on.
    let undecided = |index| Selected {
        index,
        credentials: Vec::new(),
    };
    // When another group is missing, building the full request has to
    // wait. A known credential supplying a declared header can already
    // rule that request out (OA31-057, OA31-071). Preflight can still
    // leave the field open, and a direct value takes its place.
    let check_headers = |index: usize| -> Result<(), Stop> {
        let (Some(entry), Some(headers)) = (entry, profile.parameters.get("header")) else {
            return Ok(());
        };
        if !emitted.open.is_empty() {
            return Ok(());
        }
        let elected = &profile.security[index].schemes;
        for (slot, names) in &profile.shared_keys {
            if work.is_cancelled() {
                return Err(InvocationError::cancelled().into());
            }
            let (location, field) = slot;
            if *location != "header"
                || !headers.contains_key(field)
                || profile.unsendable.contains_key(slot)
            {
                continue;
            }
            // A slot can have names from other alternatives. Only held,
            // elected contributors at this destination determine its value.
            // A disagreement already rules out a send (OA31-098), unless
            // the input supplies the field in place of the entire group.
            let mut held = None;
            let mut several = false;
            let mut conflict = None;
            for name in names {
                if work.is_cancelled() {
                    return Err(InvocationError::cancelled().into());
                }
                if emitted.keys.contains(name) {
                    held = None;
                    break;
                }
                if conflict.is_some() || !matches!(elected.get(name), Some(Family::Key("header"))) {
                    continue;
                }
                let Some(value) = entry.get(name).and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Some((first, ref key)) = held {
                    if key != &value {
                        conflict = Some(name);
                    }
                    several |= first != name;
                } else {
                    held = Some((name, value));
                }
            }
            let Some((name, key)) = held else { continue };
            if let Some(other) = conflict {
                return Err(credential_collision(name, other));
            }
            use crate::analysis::{ParameterContent, Representation};
            let invalid = match profile.content.get(slot) {
                None => !crate::request::ascii_field_value(key.as_bytes()),
                Some(Some(ParameterContent {
                    representation,
                    written: true,
                })) if field != "cookie" => match representation {
                    // The client emits JSON quotes and escapes control
                    // characters. DEL and higher bytes remain unchanged.
                    Representation::Json => key.bytes().any(|b| b >= 0x7f),
                    Representation::Text { .. } => {
                        !crate::request::ascii_field_value(key.as_bytes())
                    }
                    _ => continue,
                },
                _ => continue,
            };
            if invalid {
                let target = if several {
                    format!(
                        "/credentials/{}",
                        crate::request::pointer_token(&destination.canonical)
                    )
                } else {
                    credential_pointer(&destination.canonical, name)
                };
                return Err(crate::request::value_problem(
                    "header",
                    profile.declared_name("header", field),
                    crate::request::FIELD_VALUE.into(),
                    crate::Remedy::context(target),
                ));
            }
        }
        Ok(())
    };
    let offer = |message: &str, reason: Option<Message>| -> Result<Selected<'p>, Stop> {
        let usable: Vec<_> = alternatives
            .iter()
            .filter(|(_, index)| usable(profile, *index, emitted, destination, options))
            .collect();
        if usable.is_empty() {
            if profile.security.iter().any(|a| may_serve(a, emitted)) {
                return Ok(undecided(None));
            }
            return Err(refused_because(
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
            ));
        }
        let (offers, passed): (Vec<_>, Vec<_>) =
            (usable.into_iter()).partition(|(_, index)| lacking(*index).is_none());
        let mut stated = String::new();
        if let Some(absent) = passed.first().and_then(|(_, index)| lacking(*index)) {
            let Absent { location, name, .. } = absent;
            if offers.is_empty() {
                if !emitted.open.is_empty() {
                    return Ok(undecided(None));
                }
                return Err(refused_because(
                    "parameter-required-absent",
                    message!(
                        "The {} parameter {:?} is required, the request gives it no value, and no usable security alternative gives every such parameter one (OA31-055, OA31-098).",
                        Message::from(*location),
                        name
                    ),
                    absent.remedy.clone().missing(),
                ));
            }
            // The other alternatives are not offered, and only the input can make them so.
            let empty = Message::list(
                (emitted.absent.iter())
                    .filter(|absent| {
                        (passed.iter()).any(|(names, _)| {
                            !(absent.schemes.iter()).any(|name| names.contains(&name.as_str()))
                        })
                    })
                    .map(|absent| &absent.name),
            );
            stated = message!(
                "The operation requires a value for {}. Give it in the input to be able to choose another security alternative. ",
                empty
            )
            .to_string();
        }
        check_totals(
            offers
                .iter()
                .map(|(_, index)| adds(*index))
                .min()
                .unwrap_or(0),
        )?;
        if !partial
            && offers.len() == 1
            && let Some(index) = offers[0].1
        {
            check_headers(index)?;
        }
        Err(offered(challenge(
            &format!("{stated}{message}"),
            &offers,
            emitted,
            profile,
            (destination, server),
            options,
            work,
        )))
    };
    // Without the caller's choice, an alternative that leaves a required parameter without a
    // value is never elected.
    let serves = |i: Option<usize>| {
        usable(profile, i, emitted, destination, options) && lacking(i).is_none()
    };
    let current = |i: Option<usize>| i.is_none_or(|i| !profile.security[i].deprecated);
    let chosen = match &supplied.security {
        // A supplied set wins when it names a usable alternative.
        Some(set) => {
            let Some(chosen) = alternatives
                .iter()
                .find(|(names, _)| names.iter().copied().eq(set.iter().map(|name| &**name)))
            else {
                return offer(&unmatched(profile, set, work)?, None);
            };
            if !usable(profile, chosen.1, emitted, destination, options) {
                let alternative = &profile.security[chosen.1.expect("anonymous is usable")];
                if may_serve(alternative, emitted) {
                    return Ok(undecided(chosen.1));
                }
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
                return offer(
                    &format!("{reason} Choose a usable alternative for "),
                    Some(reason),
                );
            }
            if let Some(absent) = lacking(chosen.1) {
                if !emitted.open.is_empty() {
                    return Ok(undecided(chosen.1));
                }
                let named = if chosen.0.is_empty() {
                    "the anonymous security alternative".into()
                } else {
                    message!("the security alternative {}", listed(&chosen.0))
                };
                let mut message = message!(
                    "The {} parameter {:?} is required and has no value. Context chooses {}, which needs no credential for that field, and a credential of another alternative never fills it (OA31-055, OA31-098).",
                    Message::from(absent.location),
                    &absent.name,
                    named
                );
                if alternatives.iter().any(|(_, index)| serves(*index)) {
                    message.push_str(" Context can name an alternative that supplies it instead.");
                }
                if absent.remedy.is_stated() {
                    message.push_str(" Give it a value.");
                }
                return Err(refused_because(
                    "parameter-required-absent",
                    message,
                    absent.remedy.clone().missing(),
                ));
            }
            chosen
        }
        // The missing document may describe the login that is meant, so nothing but context
        // chooses among the rest (OA31-100, OA32-033).
        None if partial => return offer(UNAVAILABLE, None),
        None if let Some(one) = alternatives.iter().find(|(names, i)| {
            !names.is_empty()
                && serves(*i)
                && i.is_some_and(|i| groups(i).all(|g| supplied_group(g)))
        }) =>
        {
            one
        }
        None => {
            let mut satisfied = alternatives.iter().filter(|(names, index)| {
                !names.is_empty()
                    && current(*index)
                    && serves(*index)
                    && index.is_some_and(|i| {
                        groups(i).all(|g| {
                            supplied_group(g) || g.iter().any(|name| credential(name).is_some())
                        })
                    })
            });
            match (satisfied.next(), satisfied.next()) {
                (Some(_), Some(_)) => return offer(SELECT, None),
                // Different logins can act as different identities, so holding the
                // credentials of one of several does not choose it (OA31-100).
                (Some(one), None) => {
                    let credentialed = alternatives.iter().filter(|(names, index)| {
                        !names.is_empty()
                            && current(*index)
                            && usable(profile, *index, emitted, destination, options)
                    });
                    if credentialed.count() > 1 {
                        return offer(HELD, None);
                    }
                    one
                }
                (None, _) => {
                    // A credential held for any login, a usable one or not, shows that a
                    // login may be meant. Going on without one would hide that (OA31-100).
                    let configured = profile
                        .security
                        .iter()
                        .flat_map(|alternative| alternative.schemes.keys())
                        .any(|name| emitted.keys.contains(name) || credential(name).is_some());
                    match alternatives.iter().find(|(names, _)| names.is_empty()) {
                        Some(_) if configured => return offer(INCOMPLETE, None),
                        Some(anonymous) if lacking(None).is_none() => anonymous,
                        _ => return offer(MISSING, None),
                    }
                }
            }
        }
    };
    let (names, index) = chosen;
    // Only the caller's explicit election survives every possible input.
    // A parameter supplied later can change automatic selection (OA31-100).
    *explicit_choice = supplied.security.as_ref().and(*index);
    let mut selected = undecided(*index);
    let Some(index) = index.filter(|_| !names.is_empty()) else {
        return Ok(selected);
    };
    // Preserve election: a chosen credentialed alternative cannot be sent on TRACE.
    if profile.trace {
        return Err(refused_because(
            crate::analysis::TRACE_UNSENDABLE,
            message!(
                "The security alternative {} needs a credential, which a TRACE request cannot carry (OA31-109).",
                listed(names)
            ),
            crate::Remedy::context("/security"),
        ));
    }
    let alternative = &profile.security[index].schemes;
    let missing: Vec<_> = groups(index)
        .filter(|g| !supplied_group(g) && !g.iter().any(|name| credential(name).is_some()))
        .collect();
    if !missing.is_empty() {
        check_totals(adds(Some(index)))?;
        check_headers(index)?;
        // A credential under any name of a group is enough.
        let missing = (missing.into_iter()).map(|g| {
            Message::join(
                g.iter().map(|name| message!("{:?}", display_uri(name))),
                " or ",
            )
        });
        let said = message!(
            "Supply what the chosen security alternative still needs, the credential for {}, for ",
            Message::join(missing, " and for ")
        );
        let one = [chosen];
        return Err(offered(challenge(
            &said.to_string(),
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
    let mut json_headers = None;
    for (name, family) in alternative {
        if emitted.keys.contains(name) || credential(name).is_none() {
            continue;
        }
        // Before a preflight knows the input, a value there can still take the credential's place,
        // so one that cannot be sent refuses nothing yet.
        let open = emitted.open.contains(name);
        // Under OA31-098 the client supplies this logical string to the
        // parameter's own writer. A JSON string quotes outer whitespace
        // and escapes control characters. They are never raw header bytes.
        // Keep the origin grant and the prepared field checks unchanged.
        if !open
            && *family == Family::Key("header")
            && let Some(text) = credential(name).and_then(|v| v.as_str())
            && !family.sendable(&text)
        {
            let headers = match &json_headers {
                Some(known) => known,
                None => json_headers.insert(json_header_schemes(profile, work)?),
            };
            if headers.contains(name.as_str()) {
                if text.bytes().any(|b| b >= 0x7f) {
                    // This stops before the prepared-header check. As there,
                    // point to the destination if correcting this name alone
                    // would leave the same bad value under an elected alias.
                    let shared = groups(index).any(|group| {
                        group.contains(name)
                            && group.iter().any(|peer| {
                                peer != name
                                    && !emitted.keys.contains(peer)
                                    && credential(peer)
                                        .and_then(|v| v.as_str())
                                        .is_some_and(|value| value == text)
                            })
                    });
                    let target = if shared {
                        format!(
                            "/credentials/{}",
                            crate::request::pointer_token(&destination.canonical)
                        )
                    } else {
                        credential_pointer(&destination.canonical, name)
                    };
                    return Err(refused_because(
                        "credential-unsendable",
                        message!(
                            "The credential for the security scheme {:?} cannot be sent: its JSON representation contains DEL or a non-ASCII character, which this header cannot carry (OA31-071, OA31-098).",
                            display_uri(name)
                        ),
                        crate::Remedy::context(target),
                    ));
                }
                let key = Credential::api_key(&*text, vec![destination.client.clone()]);
                selected.credentials.push((name.as_str(), key));
                continue;
            }
        }
        let value = match selected_credential(*family, name, credential(name), destination) {
            Err(_) if open => continue,
            value => value?,
        };
        if !open
            && credential(name).is_some_and(|key| key.as_str().is_some_and(|key| key.is_empty()))
            && let Some((_, parameter)) = (profile.empty_refused.iter()).find(|slot| {
                (profile.shared_keys.get(slot)).is_some_and(|schemes| schemes.contains(name))
            })
        {
            return Err(refused_because(
                "credential-unsendable",
                message!(
                    "The credential for the security scheme {:?} is an empty string, and the query parameter {:?} that it supplies admits one only with allowEmptyValue: true (Swagger 2.0 §6.4.9, OA20-024).",
                    display_uri(name),
                    parameter
                ),
                crate::Remedy::context(credential_pointer(&destination.canonical, name)),
            ));
        }
        selected.credentials.push((name.as_str(), value));
    }
    Ok(selected)
}

/// Only parameters that the pinned client itself writes as JSON can
/// receive a logical credential this way. Never extend the exception to
/// a raw API key, cookie placement or adapter-supplied octets.
fn json_header_schemes<'a>(
    profile: &'a Profile,
    work: &dyn WorkControl,
) -> Result<BTreeSet<&'a str>, Stop> {
    use crate::analysis::{ParameterContent, Representation};
    let mut selected = BTreeSet::new();
    for (slot, names) in &profile.shared_keys {
        if work.is_cancelled() {
            return Err(InvocationError::cancelled().into());
        }
        let (location, field) = slot;
        if *location == "header"
            && field != "cookie"
            && profile.declares("header", field)
            && !profile.unsendable.contains_key(slot)
            && matches!(
                profile.content.get(slot),
                Some(Some(ParameterContent {
                    representation: Representation::Json,
                    written: true
                }))
            )
        {
            selected.extend(names.iter().map(String::as_str));
        }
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
                display_uri(name)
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
                display_uri(name),
                Message::from(family.unsendable())
            ),
            crate::Remedy::context(credential_pointer(&destination.canonical, name)),
        )
    })
}

/// Scheme names for a message. In OpenAPI 3.2 one can be a reference (OA32-022).
fn listed(names: impl IntoIterator<Item = impl AsRef<str>>) -> Message {
    Message::list(names.into_iter().map(|name| display_uri(name.as_ref())))
}

/// Exact, since the host sets the credential there.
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
    // Under OpenAPI 3.2 a missing document confines the call to the elected login (OA32-033).
    let confined =
        profile.kind == Kind::OpenApi32 && partial(profile, emitted, destination, options);
    profile
        .distinct
        .iter()
        .copied()
        .filter(|&i| {
            let alternative = &profile.security[i];
            !alternative.schemes.is_empty()
                && ((!alternative.deprecated && !confined) || alternative.elected(supplied))
                && usable(profile, Some(i), emitted, destination, options)
                && emitted.lacking(Some(alternative)).is_none()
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
        let alternative = index.map(|index| &profile.security[index]);
        let schemes: Vec<_> = (alternative.into_iter())
            .flat_map(|alt| alt.groups.iter().map(move |group| (group, alt)))
            .filter(|(group, _)| !group.iter().any(|n| emitted.keys.contains(n)))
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
                let describe = |name: &String| -> Cow<'_, str> {
                    if !unestablished {
                        (alt.descriptions.get(name))
                            .map_or(alt.schemes[name].description(), String::as_str)
                            .into()
                    } else if let Some(broken) = alt.unreadable.get(name) {
                        format!("{UNESTABLISHED}\n\n{}", broken.said()).into()
                    } else {
                        UNESTABLISHED.into()
                    }
                };
                let mut names = vec![(name.as_str(), describe(name))];
                names.extend(
                    (group.iter())
                        .filter(|other| *other != name)
                        .map(|other| (other.as_str(), describe(other))),
                );
                Secret {
                    names,
                    basic: alt.schemes[name] == Family::Basic,
                    oauth2: alt
                        .oauth2
                        .get(name)
                        .map(|facts| (facts, destination.base.as_str())),
                }
            })
            .collect();
        let title = if names.is_empty() {
            "No credentials".to_owned()
        } else {
            let shown: Vec<_> = names.iter().map(|name| display_uri(name)).collect();
            shown.join(" and ")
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
    /// Scheme sets a call examines to list the alternatives, and schemes to name a supplied set.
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
            [r#""clé""#, r#""/credentials/https:~1~1example.test/clé""#]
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
        // A supplied set of as many names reads each scheme once, not once for each name.
        EXAMINED.with(|e| e.set(0));
        let stray: BTreeSet<_> = (0..N).map(|i| Cow::from(format!("stray{i}"))).collect();
        let said = unmatched(profile, &stray, &control).ok().unwrap();
        assert!(said.contains("holds 2000 names"), "{said}");
        let examined = EXAMINED.with(std::cell::Cell::get);
        assert!(
            examined <= N,
            "{examined} schemes examined for {N} names and {N} alternatives"
        );
        // It stops when the call is cancelled.
        control.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(
            unmatched(profile, &stray, &control),
            Err(Stop::Ended(error)) if error.code() == InvocationError::cancelled().code()
        ));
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
