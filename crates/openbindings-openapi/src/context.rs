//! The context members the kinds read, `server`, `security` and `credentials`, and the
//! destination origin that keys credentials.
//!
//! A context is admitted whole and checked before anything it supplies is used, so a
//! context the kinds cannot read refuses before any challenge or request. Other members
//! carry no meaning. `credentials` is keyed by canonical origin, the ASCII serialization
//! of an origin as the URL Standard's parser and serializer give it: lowercase scheme and
//! host, IDNA A-labels, a bracketed IPv6 address, and no port when it is the scheme's
//! default. A key in any other form refuses, so a misspelled origin never counts as absent.
use crate::{Message, Remedy};
use crate::{
    request::decodes,
    stop::{Stop, refused_because},
};

/// Why a key of context `credentials` is refused. It never repeats the key, which the caller
/// supplied.
const ORIGIN_INVALID: &str = "Use the ASCII serialization of the origin as the credentials key, with lowercase scheme and host, IDNA A-labels, brackets around IPv6, no default port and no path, such as https://api.example.com.";
/// What a refusal of context `server.baseUrl` says. It never repeats the URL.
pub(crate) const BASE_URL_INVALID: &str = "Context server.baseUrl is not an absolute http or https URL with no userinfo, query or fragment whose path the URL parser reads unchanged, so it cannot replace the servers (OA31-088).";
use openbindings::{JsonKind, JsonRef, JsonValue};
use std::{collections::BTreeSet, net::Ipv6Addr};

/// What a context supplies, checked.
pub(crate) struct Supplied<'c> {
    /// `server`: an object holding `url`, `variables` or both, when it names a declared
    /// server.
    pub server: Option<JsonRef<'c>>,
    /// `server.baseUrl`, as the URL Standard serializes it, when it replaces the effective
    /// servers; and as supplied, as JSON text.
    pub base_url: Option<(String, &'c str)>,
    /// `security`: an exact set of scheme names; empty selects the anonymous alternative.
    pub security: Option<BTreeSet<&'c str>>,
    /// `credentials`: objects of credentials keyed by scheme name, keyed by canonical origin.
    credentials: Option<JsonRef<'c>>,
}
impl<'c> Supplied<'c> {
    /// Read a context admitted whole within `context_bytes`. Every member the kinds read is
    /// checked here: a `server` of `url` and string `variables`, or `baseUrl` alone, a
    /// `security` array of distinct names, and `credentials` objects under canonical
    /// origins. Every string in them decodes, member names included, under every origin and
    /// scheme name: one holding an unpaired surrogate refuses (OA31-127), so it is never read
    /// as absent and an anonymous alternative never runs in its place.
    pub fn read(context: Option<&'c JsonValue>, context_bytes: usize) -> Result<Self, Stop> {
        let Some(context) = context else {
            return Ok(Self {
                server: None,
                base_url: None,
                security: None,
                credentials: None,
            });
        };
        if context.bytes().len() > context_bytes {
            return Err(refused_because(
                "context-limit",
                message!(
                    "Reading context would take {} bytes, exceeding context_bytes (maximum {}).",
                    context.bytes().len(),
                    context_bytes
                ),
                Remedy::implementation_limit("context_bytes"),
            ));
        }
        let root = context.view();
        let mut server = root.get("server");
        let base_url = server.map(check_server).transpose()?.flatten();
        if base_url.is_some() {
            server = None;
        }
        let security = root.get("security").map(check_security).transpose()?;
        let credentials = root.get("credentials");
        if let Some(credentials) = credentials {
            let invalid = |cause| {
                refused_because(
                    "context-credentials-invalid",
                    message!("{} (OA31-126, OA31-127).", Message::from(cause)),
                    Remedy::context("/credentials"),
                )
            };
            for (index, entry) in credentials
                .members()
                .ok_or_else(|| {
                    invalid("Context credentials must be an object keyed by canonical origin")
                })?
                .enumerate()
            {
                let origin = entry.name.as_str().ok_or_else(|| {
                    invalid("An origin key in context credentials has an unpaired surrogate")
                })?;
                if !is_canonical_origin(origin) {
                    return Err(refused_because(
                        "credentials-origin-invalid",
                        message!(
                            "Context credentials entry {} uses a noncanonical origin (OA31-129). {}",
                            index + 1,
                            Message::from(ORIGIN_INVALID)
                        ),
                        Remedy::context("/credentials").stated(),
                    ));
                }
                if entry.value.kind() != JsonKind::Object {
                    return Err(invalid(
                        "An origin entry in context credentials must be an object keyed by scheme name",
                    ));
                }
                if !decodes(entry.value) {
                    return Err(invalid(
                        "A name or string in context credentials has an unpaired surrogate",
                    ));
                }
            }
        }
        Ok(Self {
            server,
            base_url,
            security,
            credentials,
        })
    }
    /// The credentials supplied for `origin`, keyed by scheme name.
    pub fn credentials_for(&self, origin: &str) -> Option<JsonRef<'c>> {
        self.credentials.and_then(|c| c.get(origin))
    }
}

fn check_security(names: JsonRef<'_>) -> Result<BTreeSet<&str>, Stop> {
    let items = names.elements().ok_or_else(|| refused_because(
        "context-security-invalid",
        "Context security must be an array (OA31-126). Give the scheme names of one security alternative, or [] for the anonymous alternative.".into(),
        Remedy::context("/security").stated(),
    ))?;
    let mut set = BTreeSet::new();
    for (index, item) in items.enumerate() {
        let invalid = |reason| {
            refused_because(
                "context-security-invalid",
                message!(
                    "Context security entry {}{} (OA31-126, OA31-127). Give the distinct scheme names of one alternative, or [] for the anonymous alternative.",
                    index + 1,
                    Message::from(reason)
                ),
                Remedy::context(format!("/security/{index}")).stated(),
            )
        };
        let name = item.as_str().ok_or_else(|| {
            invalid(if item.kind() == JsonKind::String {
                " has an unpaired surrogate"
            } else {
                " must be a scheme name string"
            })
        })?;
        if !set.insert(name) {
            return Err(invalid(" repeats an earlier scheme name"));
        }
    }
    Ok(set)
}

/// Read the shape of a server selection before using any of its members.
fn check_server(server: JsonRef<'_>) -> Result<Option<(String, &str)>, Stop> {
    let invalid = |pointer, cause| {
        refused_because(
            "context-server-invalid",
            message!("{} (OA31-126, OA31-127).", Message::from(cause)),
            Remedy::context(pointer),
        )
    };
    let members = server
        .members()
        .ok_or_else(|| invalid("/server", "Context server must be an object"))?;
    let mut names = BTreeSet::new();
    let mut base_url = None;
    for member in members {
        let name = member.name.as_str().ok_or_else(|| {
            invalid(
                "/server",
                "A member name of context server has an unpaired surrogate",
            )
        })?;
        let pointer = match name {
            "url" => "/server/url",
            "variables" => "/server/variables",
            "baseUrl" => "/server/baseUrl",
            _ => {
                return Err(invalid(
                    "/server",
                    "Context server has an undefined member. The defined members are url, variables and baseUrl",
                ));
            }
        };
        if !names.insert(name) {
            return Err(invalid(pointer, "Context server repeats the member"));
        }
        match name {
            "url" => {
                member.value.as_str().ok_or_else(|| {
                    invalid(
                        pointer,
                        "Context server.url must be a string of Unicode scalar values",
                    )
                })?;
            }
            "baseUrl" => {
                let written = member.value.as_str().ok_or_else(|| {
                    invalid(
                        pointer,
                        "Context server.baseUrl must be a string of Unicode scalar values",
                    )
                })?;
                let serialized = crate::server::normalized(written).ok_or_else(|| {
                    refused_because(
                        "base-url-invalid",
                        BASE_URL_INVALID.into(),
                        Remedy::context(pointer),
                    )
                })?;
                base_url = Some((serialized, member.value.text()));
            }
            _ => {
                let mut variables = BTreeSet::new();
                for variable in member
                    .value
                    .members()
                    .ok_or_else(|| invalid(pointer, "Context server.variables must be an object"))?
                {
                    let name = variable.name.as_str().ok_or_else(|| {
                        invalid(
                            pointer,
                            "A context server.variables key has an unpaired surrogate",
                        )
                    })?;
                    if !variables.insert(name) {
                        return Err(invalid(
                            pointer,
                            "Context server.variables repeats a variable name",
                        ));
                    }
                    if variable.value.as_str().is_none() {
                        return Err(invalid(
                            pointer,
                            "A context server.variables value must be a string of Unicode scalar values",
                        ));
                    }
                }
            }
        }
    }
    if base_url.is_some() && names.len() > 1 {
        return Err(refused_because(
            "context-server-invalid",
            "Context server combines baseUrl with a declared server selection (OA31-126, OA31-127). Choose one selection in context server.".into(),
            Remedy::context("/server").stated(),
        ));
    }
    Ok(base_url)
}

/// Whether `key` is a canonical origin: the ASCII serialization of the origin of the URL it
/// spells, exactly. An opaque origin has none.
pub(crate) fn is_canonical_origin(key: &str) -> bool {
    url::Url::parse(key).is_ok_and(|url| {
        let origin = url.origin();
        origin.is_tuple() && origin.ascii_serialization() == key
    })
}

/// Loopback hosts admitted by OA31-102.
pub(crate) fn loopback_host(host: url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(domain) => domain == "localhost",
        url::Host::Ipv4(address) => address.octets()[0] == 127,
        url::Host::Ipv6(address) => address == Ipv6Addr::LOCALHOST,
    }
}

/// Where an invocation's first request goes, from the server URL it starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    /// The elected server URL, including its path and trailing slash, for API URL resolution.
    pub base: String,
    /// The canonical origin, which keys the credentials the request may carry.
    pub canonical: String,
    /// The same origin as the client spells it (`scheme://host:port`), which the origins a
    /// client credential is released to are compared with.
    pub client: String,
    /// Whether the origin is `https` or a loopback host, the only places a bearer token goes.
    pub secure: bool,
}
impl Destination {
    /// The destination of a resolved absolute server URL, or `None` when it cannot be sent:
    /// the URL Standard's parser rejects it, or it is not `http` or `https`, or the client
    /// cannot read it.
    pub fn of(resolved: String) -> Option<Self> {
        let client = dynamic_openapi_client::uri::origin(&resolved).ok()?;
        let url = url::Url::parse(&resolved).ok()?;
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
            return None;
        }
        let origin = url.origin();
        if !origin.is_tuple() {
            return None;
        }
        Some(Self {
            base: resolved,
            canonical: origin.ascii_serialization(),
            client,
            secure: url.scheme() == "https" || loopback_host(url.host()?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_origins_are_exact_ascii_serializations() {
        for key in [
            "https://api.example.com",
            "http://api.example.com:8080",
            "https://xn--bcher-kva.example",
            "http://127.0.0.1",
            "http://[::1]:8080",
            "wss://stream.example.com",
        ] {
            assert!(is_canonical_origin(key), "{key}");
        }
        for key in [
            "https://api.example.com/",
            "https://api.example.com/tenant-a",
            "https://api.example.com?x",
            "https://API.example.com",
            "https://api.example.com:443",
            "HTTPS://api.example.com",
            "https://user@api.example.com",
            "https://bücher.example",
            "http://[0:0:0:0:0:0:0:1]",
            "http://127.1",
            "urn:example:api",
            "api.example.com",
            "",
        ] {
            assert!(!is_canonical_origin(key), "{key}");
        }
    }

    #[test]
    fn a_destination_is_its_canonical_origin_and_whether_a_bearer_token_may_go_there() {
        let of =
            |url: &str| Destination::of(url.to_owned()).map(|d| (d.canonical, d.client, d.secure));
        let owned = |canonical: &str, client: &str, secure| {
            Some((canonical.to_owned(), client.to_owned(), secure))
        };
        assert_eq!(
            of("https://API.Example.com:443/v1"),
            owned(
                "https://api.example.com",
                "https://api.example.com:443",
                true
            )
        );
        assert_eq!(
            of("http://api.example.com/v1"),
            owned("http://api.example.com", "http://api.example.com:80", false)
        );
        for loopback in [
            "http://localhost:8080",
            "http://127.0.0.1",
            "http://127.9.9.9",
            "http://[::1]",
        ] {
            assert_eq!(of(loopback).map(|d| d.2), Some(true), "{loopback}");
        }
        for remote in [
            "http://localhost.example",
            "http://128.0.0.1",
            "http://[::2]",
        ] {
            assert_eq!(of(remote).map(|d| d.2), Some(false), "{remote}");
        }
        // The URL Standard reads `127.1` as an IPv4 address, as native and Fetch hosts do.
        assert_eq!(
            of("http://127.1/").map(|d| d.0).as_deref(),
            Some("http://127.0.0.1")
        );
        for unusable in [
            "ftp://files.example",
            "https://user@a.example",
            "/relative",
            "https://[v1.x]/",
        ] {
            assert!(of(unusable).is_none(), "{unusable}");
        }
    }
}
