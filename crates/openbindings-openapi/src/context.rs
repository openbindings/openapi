//! The context members the kinds read, `server`, `security` and `credentials`, and the
//! destination origin that keys credentials.
//!
//! A context is admitted whole and checked before anything it supplies is used, so a
//! context the kinds cannot read refuses before any challenge or request. Other members
//! carry no meaning. `credentials` is keyed by canonical origin, the ASCII serialization
//! of an origin as the URL Standard's parser and serializer give it: lowercase scheme and
//! host, IDNA A-labels, a bracketed IPv6 address, and no port when it is the scheme's
//! default. A key in any other form refuses, so a misspelled origin never counts as absent.
use crate::{
    request::decodes,
    stop::{Stop, refused_because},
};

/// Why a key of context `credentials` is refused. It never repeats the key, which the caller
/// supplied.
const ORIGIN_INVALID: &str = "A key of context credentials is not a canonical origin: the ASCII serialization of an origin, with its scheme and host in lowercase, IDNA A-labels, a bracketed IPv6 address, no port when it is the scheme's default and no path, such as https://api.example.com (OA31-129).";
/// What a refusal of context `security` says.
const SECURITY_INVALID: &str = "Context security is not an array of distinct scheme names, each a string with no unpaired surrogate (OA31-126, OA31-127); give the scheme names of one security alternative, or [] for the anonymous one.";
/// What a refusal of context `credentials` says.
const CREDENTIALS_INVALID: &str = "Context credentials is not an object holding, under each canonical origin, an object of credentials by scheme name, with no string holding an unpaired surrogate (OA31-126, OA31-127).";
/// What a refusal of context `server` says.
const SERVER_INVALID: &str = "Context server is not an object holding url, a string naming a declared server, and variables, an object of strings by name, or holding baseUrl alone, with no string holding an unpaired surrogate (OA31-126, OA31-127).";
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
                format!(
                    "The context passes this host's Options.context_bytes, {context_bytes}, so it is not read."
                ),
            ));
        }
        let root = context.view();
        let mut server = root.get("server");
        let base_url = server.map(check_server).transpose()?.flatten();
        if base_url.is_some() {
            server = None;
        }
        let security = root
            .get("security")
            .map(|names| {
                let refused =
                    || refused_because("context-security-invalid", SECURITY_INVALID.to_owned());
                let mut set = BTreeSet::new();
                for name in names.elements().ok_or_else(refused)? {
                    if !set.insert(name.as_str().ok_or_else(refused)?) {
                        return Err(refused());
                    }
                }
                Ok(set)
            })
            .transpose()?;
        let credentials = root.get("credentials");
        if let Some(credentials) = credentials {
            let refused = || {
                refused_because(
                    "context-credentials-invalid",
                    CREDENTIALS_INVALID.to_owned(),
                )
            };
            for entry in credentials.members().ok_or_else(refused)? {
                let origin = entry.name.as_str().ok_or_else(refused)?;
                if !is_canonical_origin(origin) {
                    return Err(refused_because(
                        "credentials-origin-invalid",
                        ORIGIN_INVALID.to_owned(),
                    ));
                }
                if entry.value.kind() != JsonKind::Object || !decodes(entry.value) {
                    return Err(refused());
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

/// A `server` the kinds define: `url`, `variables` or both, or `baseUrl` alone;
/// `variables` maps distinct names to strings. Every string decodes: one holding an unpaired
/// surrogate refuses, and is never read as absent. A `baseUrl` is an absolute `http` or `https`
/// URL with no userinfo, query or fragment, whose path the URL Standard's parser reads
/// unchanged; it is returned serialized, with its JSON text as supplied.
fn check_server(server: JsonRef<'_>) -> Result<Option<(String, &str)>, Stop> {
    let refused = || refused_because("context-server-invalid", SERVER_INVALID.to_owned());
    let mut names = BTreeSet::new();
    let mut base_url = None;
    for member in server.members().ok_or_else(refused)? {
        let name = member.name.as_str().ok_or_else(refused)?;
        if !names.insert(name) {
            return Err(refused());
        }
        match name {
            // A string that does not decode, holding an unpaired surrogate, is malformed,
            // never absent.
            "url" if member.value.as_str().is_some() => {}
            "baseUrl" => {
                let written = member.value.as_str().ok_or_else(refused)?;
                let serialized = crate::server::normalized(written).ok_or_else(|| {
                    refused_because("base-url-invalid", BASE_URL_INVALID.to_owned())
                })?;
                base_url = Some((serialized, member.value.text()));
            }
            "variables" => {
                let mut variables = BTreeSet::new();
                for variable in member.value.members().ok_or_else(refused)? {
                    let variable_name = variable.name.as_str().ok_or_else(refused)?;
                    if variable.value.as_str().is_none() || !variables.insert(variable_name) {
                        return Err(refused());
                    }
                }
            }
            _ => return Err(refused()),
        }
    }
    // A base URL replaces the effective servers, so nothing else may elect one.
    if base_url.is_some() && names.len() > 1 {
        return Err(refused());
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
