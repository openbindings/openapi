//! Context challenges: the `{message, schema}` carrier of the pinned context interface.
//!
//! A challenge's schema describes the whole context object the next attempt supplies, since
//! nothing outside it should be supplied. The kinds read three context members: `server`,
//! `security` (an exact set of scheme names) and `credentials` (keyed by canonical origin,
//! then by scheme name). Alternatives are titled `oneOf` branches told apart by their exact
//! `security` set, so no answer satisfies two; a single alternative is the schema itself.
//! The server fields this attempt applied, only the recognized non-secret ones that decided
//! the destination, are required once as a `const`, beside the branches. Tokens, API keys
//! and Basic passwords are `writeOnly` strings. A Basic user name is a plain string.
//! A server challenge offers each declared server as a branch titled
//! by its URL, in document order, with the server's own `description`. Messages and other
//! titles are fixed text whose only variable parts are canonical origins and scheme names;
//! nothing from a response appears.
//!
//! Every challenge is written incrementally through a writer bounded by
//! `Options.result_bytes`, and none is ever returned truncated.
use crate::{
    Message, Remedy,
    stop::{Stop, refused_because},
};
use openbindings::JsonValue;
use openbindings_invocation::{ContextChallenge, InvocationError};

/// The challenge `built` holds, or the refusal of one that would not fit within its budget
/// or could not be written, or the cancellation that stopped it.
pub(crate) fn offered(built: Result<InvocationError, InvocationError>) -> Stop {
    match built {
        Ok(challenge) => Stop::Ended(challenge),
        Err(error) if error.code() == "ERR_REFUSED" => refused_because(
            "challenge-limit",
            "The context challenge this call needs does not fit within result_bytes.".into(),
            crate::Remedy::implementation_limit("result_bytes"),
        ),
        Err(error) => Stop::Ended(error),
    }
}

/// The credentials one alternative needs: the destination's canonical origin, and each
/// scheme name with what its credential is.
pub(crate) struct Credentials<'a> {
    pub origin: &'a str,
    pub schemes: &'a [(&'a str, Secret<'a>)],
}
/// What one credential is: a secret string, or a user name and password for HTTP Basic.
#[derive(Clone, Copy)]
pub(crate) struct Secret<'a> {
    pub aliases: &'a [String],
    pub description: &'a str,
    /// Whether the credential is `{username, password}` rather than a string.
    pub basic: bool,
    /// The access token's OAuth facts and the effective API server URL.
    pub oauth2: Option<(&'a crate::security::OAuth2, &'a str)>,
}

/// Resolve an API endpoint after server election and apply the challenge's transport policy.
fn oauth_endpoint(reference: &str, base: &str) -> Option<String> {
    let (endpoint, parsed) = match url::Url::parse(reference) {
        Ok(parsed) => (std::borrow::Cow::Borrowed(reference), parsed),
        Err(_) => {
            let uri = dynamic_openapi_client::uri::resolve(reference, base).ok()?;
            let parsed = url::Url::parse(&uri).ok()?;
            (std::borrow::Cow::Owned(uri), parsed)
        }
    };
    let allowed = parsed.scheme() == "https"
        || (parsed.scheme() == "http"
            && fluent_uri::Uri::parse(endpoint.as_ref())
                .is_ok_and(|uri| uri.authority().is_some())
            && parsed.host().is_some_and(crate::context::loopback_host));
    allowed.then(|| endpoint.into_owned())
}

/// Whether facts several OAuth or OpenID Connect schemes share for one credential establish
/// one sign-in at the elected server: an authorization URL and a token URL, and every other
/// scheme's reference under either key, resolve and are the same full URL, path included.
pub(crate) fn established(facts: &crate::security::OAuth2, base: &str) -> bool {
    ["authorizationUrl", "tokenUrl"].into_iter().all(|key| {
        let mut urls = (facts.endpoints.iter())
            .filter(|(k, _)| *k == key)
            .map(|(_, reference)| {
                oauth_endpoint(reference, base).and_then(|url| url::Url::parse(&url).ok())
            });
        match urls.next() {
            Some(Some(first)) => urls.all(|url| url.as_ref() == Some(&first)),
            _ => false,
        }
    })
}

/// A challenge under construction: one titled branch per security alternative.
pub(crate) struct Challenge<'u> {
    writer: Bounded,
    /// The server fields this attempt applied, as JSON text, asked for again unchanged.
    server: Option<&'u str>,
    branches: usize,
    written: usize,
}
impl<'u> Challenge<'u> {
    /// Begin a challenge with `branches` alternatives within `limit` bytes. With several,
    /// the applied `server` is required once, beside the `oneOf`; a single alternative is
    /// the whole schema and requires it itself.
    pub fn new(
        message: &str,
        remedy: Remedy,
        server: Option<&'u str>,
        branches: usize,
        limit: usize,
    ) -> Result<Self, InvocationError> {
        let mut writer = Bounded::new(limit);
        writer.envelope(message, remedy)?;
        if branches > 1 {
            if let Some(server) = server {
                writer.raw("\"type\":\"object\",\"properties\":{\"server\":{\"const\":")?;
                writer.raw(server)?;
                writer.raw("}},\"required\":[\"server\"],")?;
            }
            writer.raw("\"oneOf\":[")?;
        }
        Ok(Self {
            writer,
            server,
            branches,
            written: 0,
        })
    }
    /// One security alternative: its exact scheme set, empty for the anonymous one, and the
    /// credentials it needs, all required.
    pub fn branch(
        &mut self,
        title: &str,
        schemes: &[&str],
        credentials: Option<Credentials<'_>>,
    ) -> Result<(), InvocationError> {
        if self.written > 0 {
            self.writer.raw(",")?;
        }
        self.written += 1;
        let server = if self.branches == 1 {
            self.server
        } else {
            None
        };
        let w = &mut self.writer;
        if self.branches > 1 {
            w.raw("{")?;
        }
        w.raw("\"title\":")?;
        w.string(title)?;
        w.raw(",\"type\":\"object\",\"properties\":{")?;
        let mut required = Vec::with_capacity(3);
        if let Some(server) = server {
            w.raw("\"server\":{\"const\":")?;
            w.raw(server)?;
            w.raw("},")?;
            required.push("server");
        }
        w.raw("\"security\":")?;
        w.schemes(schemes)?;
        required.push("security");
        if let Some(credentials) = credentials.filter(|c| !c.schemes.is_empty()) {
            w.raw(",")?;
            w.credentials(&credentials)?;
            required.push("credentials");
        }
        w.raw("},\"required\":")?;
        w.list(required)?;
        w.raw("}")
    }
    /// The finished challenge, or a refusal when it would not fit or was left incomplete.
    pub fn finish(mut self) -> Result<InvocationError, InvocationError> {
        if self.written != self.branches {
            return Err(InvocationError::refused());
        }
        if self.branches > 1 {
            self.writer.raw("]}")?;
        }
        self.writer.raw("}")?;
        finish(self.writer)
    }
}

/// The `server` branch of a base URL of the caller's own, which replaces the effective
/// servers.
const BASE_URL: &str = "{\"title\":\"A base URL of the caller's own\",\"type\":\"object\",\"properties\":{\"baseUrl\":{\"type\":\"string\",\"format\":\"uri\",\"description\":\"An absolute http or https URL with no userinfo, query or fragment; it replaces the operation's servers.\"}},\"required\":[\"baseUrl\"],\"additionalProperties\":false}";

/// One declared server a server challenge offers: its URL as written, which a caller
/// names to choose it, its `description`, when the document gives one, and the variables
/// a caller may give it.
pub(crate) struct Declared<'a> {
    pub url: &'a str,
    pub description: Option<&'a str>,
    pub variables: Vec<Variable<'a>>,
}
/// A server variable a caller may give: its name, the values its `enum` allows, in document
/// order, `None` when none limits them, and its `default`, when it has one.
pub(crate) struct Variable<'a> {
    pub name: &'a str,
    pub allowed: Option<Vec<&'a str>>,
    pub default: Option<&'a str>,
}

/// A challenge asking for `server.url`: one branch per server `declared`, in the order
/// given, titled by its URL and carrying its `description`; and, when `base_url` allows
/// it, a branch for a base URL of the caller's own instead. Each declared server's branch
/// has `variables`: those already chosen, `kept` (each name and its value as JSON text),
/// required again unchanged as a `const`; the variables `named`, required beside them; and
/// the other variables the server's URL substitutes, optional. Each variable a caller may
/// give is a string, with the values its `enum` allows and its `default`. The branches are
/// titled `oneOf` branches: each fixes its URL, and the base URL branch requires `baseUrl`
/// alone, so a `server` satisfies one at most, and an answer keeps every choice already
/// made (OA31-131). Each branch, and its `variables`, is closed, as the kinds refuse a
/// `server` with another member, or a variable the server does not declare, so a caller
/// that merges an answer into what it holds replaces `server` whole. A sole branch is the
/// whole `server` schema.
pub(crate) fn server(
    message: &str,
    remedy: Remedy,
    declared: &[Declared<'_>],
    kept: &[(&str, &str)],
    named: &[&str],
    base_url: bool,
    limit: usize,
) -> Stop {
    let built = (|| {
        let mut w = Bounded::new(limit);
        w.envelope(message, remedy)?;
        w.raw("\"type\":\"object\",\"properties\":{\"server\":")?;
        let branches = declared.len() + usize::from(base_url);
        if branches > 1 {
            w.raw("{\"oneOf\":[")?;
        }
        for (i, server) in declared.iter().enumerate() {
            if i > 0 {
                w.raw(",")?;
            }
            w.declared(server, kept, named)?;
        }
        if base_url {
            if !declared.is_empty() {
                w.raw(",")?;
            }
            w.raw(BASE_URL)?;
        }
        if branches > 1 {
            w.raw("]}")?;
        }
        w.raw("},\"required\":[\"server\"]}}")?;
        finish(w)
    })();
    offered(built)
}

/// A challenge asking for a base URL of the caller's own, the only server that can stand
/// for a relative server URL with no base an HTTP request can be sent from.
pub(crate) fn base_url(message: &str, remedy: Remedy, limit: usize) -> Stop {
    let built = (|| {
        let mut w = Bounded::new(limit);
        w.envelope(message, remedy)?;
        w.raw("\"type\":\"object\",\"properties\":{\"server\":")?;
        w.raw(BASE_URL)?;
        w.raw("},\"required\":[\"server\"]}}")?;
        finish(w)
    })();
    offered(built)
}

fn finish(writer: Bounded) -> Result<InvocationError, InvocationError> {
    let v = JsonValue::parse(writer.text()?).map_err(|_| InvocationError::refused())?;
    ContextChallenge::try_from(v)
        .map(InvocationError::challenge)
        .map_err(|_| InvocationError::refused())
}

/// Serialize incrementally through a bounded writer.
struct Bounded {
    bytes: Vec<u8>,
    limit: usize,
}
impl std::io::Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other("challenge limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Bounded {
    fn new(limit: usize) -> Self {
        Self {
            bytes: vec![],
            limit,
        }
    }
    fn envelope(&mut self, cause: &str, remedy: Remedy) -> Result<(), InvocationError> {
        self.raw("{\"message\":")?;
        self.string(&remedy.render(Message::default().value(cause)))?;
        self.raw(",\"schema\":{")
    }

    fn raw(&mut self, s: &str) -> Result<(), InvocationError> {
        std::io::Write::write_all(self, s.as_bytes()).map_err(|_| InvocationError::refused())
    }
    fn string(&mut self, s: &str) -> Result<(), InvocationError> {
        serde_json_compat::to_writer(self, s).map_err(|_| InvocationError::refused())
    }
    fn list<'a>(
        &mut self,
        items: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), InvocationError> {
        self.raw("[")?;
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                self.raw(",")?;
            }
            self.string(item)?;
        }
        self.raw("]")
    }
    fn text(self) -> Result<String, InvocationError> {
        String::from_utf8(self.bytes).map_err(|_| InvocationError::refused())
    }
    /// One declared server's branch of a server challenge ([`server`]).
    fn declared(
        &mut self,
        server: &Declared<'_>,
        kept: &[(&str, &str)],
        named: &[&str],
    ) -> Result<(), InvocationError> {
        self.raw("{\"title\":")?;
        self.string(server.url)?;
        if let Some(description) = server.description {
            self.raw(",\"description\":")?;
            self.string(description)?;
        }
        self.raw(",\"type\":\"object\",\"properties\":{\"url\":{\"type\":\"string\",\"enum\":")?;
        self.list([server.url])?;
        self.raw("}")?;
        let declared = |name: &str| server.variables.iter().find(|v| v.name == name);
        let optional: Vec<&Variable<'_>> = (server.variables.iter())
            .filter(|v| !kept.iter().any(|(name, _)| *name == v.name) && !named.contains(&v.name))
            .collect();
        let required = !kept.is_empty() || !named.is_empty();
        if required || !optional.is_empty() {
            self.raw(",\"variables\":{\"type\":\"object\",\"properties\":{")?;
            for (i, (name, value)) in kept.iter().enumerate() {
                if i > 0 {
                    self.raw(",")?;
                }
                self.string(name)?;
                self.raw(":{\"const\":")?;
                self.raw(value)?;
                self.raw("}")?;
            }
            let asked = named
                .iter()
                .map(|name| (*name, declared(name)))
                .chain(optional.iter().map(|v| (v.name, Some(*v))));
            for (i, (name, variable)) in asked.enumerate() {
                if i > 0 || !kept.is_empty() {
                    self.raw(",")?;
                }
                self.variable(name, variable)?;
            }
            self.raw("}")?;
            if required {
                self.raw(",\"required\":")?;
                self.list(
                    kept.iter()
                        .map(|(name, _)| *name)
                        .chain(named.iter().copied()),
                )?;
            }
            self.raw(",\"additionalProperties\":false}")?;
        }
        if required {
            self.raw("},\"required\":[\"url\",\"variables\"],\"additionalProperties\":false}")
        } else {
            self.raw("},\"required\":[\"url\"],\"additionalProperties\":false}")
        }
    }
    /// One server variable a caller may give: a string, with the values its `enum` allows
    /// and its `default`, when the server declares them.
    fn variable(
        &mut self,
        name: &str,
        declared: Option<&Variable<'_>>,
    ) -> Result<(), InvocationError> {
        self.string(name)?;
        self.raw(":{\"type\":\"string\"")?;
        if let Some(allowed) = declared.and_then(|v| v.allowed.as_ref()) {
            self.raw(",\"enum\":")?;
            self.list(allowed.iter().copied())?;
        }
        if let Some(default) = declared.and_then(|v| v.default) {
            self.raw(",\"default\":")?;
            self.string(default)?;
        }
        self.raw("}")
    }
    /// The schema of an exact set of scheme names; empty is the anonymous alternative.
    fn schemes(&mut self, names: &[&str]) -> Result<(), InvocationError> {
        if names.is_empty() {
            return self.raw("{\"const\":[]}");
        }
        let count = names.len().to_string();
        self.raw("{\"type\":\"array\",\"uniqueItems\":true,\"minItems\":")?;
        self.raw(&count)?;
        self.raw(",\"maxItems\":")?;
        self.raw(&count)?;
        self.raw(",\"items\":{\"enum\":")?;
        self.list(names.iter().copied())?;
        self.raw("}}")
    }
    fn oauth2(
        &mut self,
        facts: &crate::security::OAuth2,
        base: &str,
    ) -> Result<(), InvocationError> {
        self.raw(",\"oauth2\":{")?;
        let mut separator = "";
        let mut keys = Vec::with_capacity(4);
        for (key, reference) in &facts.endpoints {
            // A later reference under a key is another scheme's, the same sign-in.
            if keys.contains(key) {
                continue;
            }
            keys.push(*key);
            let Some(url) = oauth_endpoint(reference, base) else {
                continue;
            };
            self.raw(separator)?;
            self.string(key)?;
            self.raw(":")?;
            self.string(&url)?;
            separator = ",";
        }
        if let Some(scopes) = &facts.scopes {
            self.raw(separator)?;
            self.raw("\"scopes\":")?;
            self.raw(scopes)?;
        }
        self.raw("}")
    }

    /// `"credentials"`: under the destination origin, each named secret string, all required.
    fn credentials(&mut self, credentials: &Credentials<'_>) -> Result<(), InvocationError> {
        self.raw("\"credentials\":{\"type\":\"object\",\"properties\":{")?;
        self.string(credentials.origin)?;
        self.raw(":{\"type\":\"object\",\"properties\":{")?;
        let mut first = true;
        for (preferred, secret) in credentials.schemes {
            for name in std::iter::once(*preferred).chain(
                secret
                    .aliases
                    .iter()
                    .map(String::as_str)
                    .filter(|n| n != preferred),
            ) {
                if !first {
                    self.raw(",")?;
                }
                first = false;
                self.string(name)?;
                if secret.basic {
                    self.raw(":{\"type\":\"object\",\"properties\":{\"username\":{\"type\":\"string\"},\"password\":{\"type\":\"string\",\"writeOnly\":true}},\"required\":[\"username\",\"password\"],\"additionalProperties\":false,\"description\":")?;
                } else {
                    self.raw(":{\"type\":\"string\",\"writeOnly\":true,\"description\":")?;
                }
                self.string(secret.description)?;
                if let Some((facts, base)) = secret.oauth2 {
                    self.oauth2(facts, base)?;
                }
                self.raw("}")?;
            }
        }
        self.raw("},\"required\":")?;
        self.list(
            credentials
                .schemes
                .iter()
                .filter(|(_, s)| s.aliases.len() < 2)
                .map(|(name, _)| *name),
        )?;
        let mut first_group = true;
        for (_, secret) in credentials
            .schemes
            .iter()
            .filter(|(_, s)| s.aliases.len() > 1)
        {
            self.raw(if first_group { ",\"allOf\":[" } else { "," })?;
            first_group = false;
            self.raw("{\"anyOf\":[")?;
            for (i, alias) in secret.aliases.iter().enumerate() {
                if i > 0 {
                    self.raw(",")?;
                }
                self.raw("{\"required\":")?;
                self.list([alias.as_str()])?;
                self.raw("}")?;
            }
            self.raw("]}")?;
        }
        if !first_group {
            self.raw("]")?;
        }
        self.raw("}},\"required\":")?;
        self.list([credentials.origin])?;
        self.raw("}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json_compat::{Value, json};
    fn schema(error: InvocationError) -> Value {
        let data = error.context_required().unwrap();
        serde_json_compat::from_str(data.value().value().get("schema").unwrap().text()).unwrap()
    }
    fn secret(description: &str) -> Secret<'_> {
        Secret {
            aliases: &[],
            description,
            basic: false,
            oauth2: None,
        }
    }
    fn challenge(limit: usize) -> Result<InvocationError, InvocationError> {
        let mut c = Challenge::new(
            "Supply a token.",
            Remedy::context("/credentials").stated(),
            None,
            1,
            limit,
        )?;
        let schemes = [("Token", secret("A bearer token."))];
        c.branch(
            "Token",
            &["Token"],
            Some(Credentials {
                origin: "https://a.test",
                schemes: &schemes,
            }),
        )?;
        c.finish()
    }
    #[test]
    fn exact_challenge_budget_and_one_over() {
        let e = challenge(4096).unwrap();
        let full = e.to_json().unwrap();
        let n = full.get("data").expect("challenge data").text().len();
        assert!(challenge(n).is_ok());
        let Stop::Refused(why) = offered(challenge(n - 1)) else {
            panic!("expected a challenge limit");
        };
        assert_eq!(why.code(), "challenge-limit");
        assert!(crate::test_reason::refusal_values(&why).is_empty());
    }
    #[test]
    fn a_single_alternative_is_the_schema_itself() {
        let schema = schema(challenge(4096).unwrap());
        assert_eq!(
            schema,
            json!({
                "title": "Token",
                "type": "object",
                "properties": {
                    "security": {"type": "array", "uniqueItems": true, "minItems": 1, "maxItems": 1, "items": {"enum": ["Token"]}},
                    "credentials": {
                        "type": "object",
                        "properties": {"https://a.test": {
                            "type": "object",
                            "properties": {"Token": {"type": "string", "writeOnly": true, "description": "A bearer token."}},
                            "required": ["Token"]
                        }},
                        "required": ["https://a.test"]
                    }
                },
                "required": ["security", "credentials"]
            })
        );
    }
    #[test]
    fn server_challenges_are_bounded_and_carry_supplied_variables() {
        let server = |message, urls, kept, named, limit| {
            InvocationError::from(server(
                message,
                Remedy::context("/server").stated(),
                urls,
                kept,
                named,
                true,
                limit,
            ))
        };
        let base_url = |message, limit| {
            InvocationError::from(base_url(
                message,
                Remedy::context("/server/baseUrl").stated(),
                limit,
            ))
        };
        // Two declared servers, in the order given, the second described.
        let declared = [
            Declared {
                url: "https://two.test",
                description: None,
                variables: vec![],
            },
            Declared {
                url: "https://{region}.one.test/{stage}",
                description: Some("Production"),
                variables: vec![
                    Variable {
                        name: "region",
                        allowed: Some(vec!["eu", "us"]),
                        default: Some("us"),
                    },
                    Variable {
                        name: "stage",
                        allowed: None,
                        default: Some("v1"),
                    },
                ],
            },
        ];
        assert_eq!(
            server("Choose.", &declared, &[], &[], 4096).code(),
            "CONTEXT_REQUIRED"
        );
        assert_eq!(
            server("Choose.", &declared, &[], &[], 64).code(),
            "ERR_REFUSED"
        );
        let with = schema(server(
            "Choose.",
            &declared,
            &[("region", r#""eu""#)],
            &[],
            4096,
        ));
        // Each declared server is a branch titled by its URL, with its description. A
        // variable already chosen is required again unchanged, and every other variable
        // the server's URL substitutes may be given, with its enum and default.
        let kept_region = json!({
            "type": "object",
            "properties": {"region": {"const": "eu"}},
            "required": ["region"],
            "additionalProperties": false
        });
        assert_eq!(
            with["properties"]["server"]["oneOf"][0],
            json!({
                "title": "https://two.test",
                "type": "object",
                "properties": {
                    "url": {"type": "string", "enum": ["https://two.test"]},
                    "variables": kept_region
                },
                "required": ["url", "variables"],
                "additionalProperties": false
            })
        );
        assert_eq!(
            with["properties"]["server"]["oneOf"][1],
            json!({
                "title": "https://{region}.one.test/{stage}",
                "description": "Production",
                "type": "object",
                "properties": {
                    "url": {"type": "string", "enum": ["https://{region}.one.test/{stage}"]},
                    "variables": {
                        "type": "object",
                        "properties": {
                            "region": {"const": "eu"},
                            "stage": {"type": "string", "default": "v1"}
                        },
                        "required": ["region"],
                        "additionalProperties": false
                    }
                },
                "required": ["url", "variables"],
                "additionalProperties": false
            })
        );
        // With nothing chosen, the variables are optional; a variable asked for is
        // required, with its enum and default.
        let open = schema(server("Choose.", &declared, &[], &[], 4096));
        assert_eq!(
            open["properties"]["server"]["oneOf"][1]["properties"]["variables"],
            json!({
                "type": "object",
                "properties": {
                    "region": {"type": "string", "enum": ["eu", "us"], "default": "us"},
                    "stage": {"type": "string", "default": "v1"}
                },
                "additionalProperties": false
            })
        );
        assert_eq!(
            open["properties"]["server"]["oneOf"][1]["required"],
            json!(["url"])
        );
        assert!(
            open["properties"]["server"]["oneOf"][0]["properties"]
                .get("variables")
                .is_none()
        );
        let asked = schema(server("Choose.", &declared[1..], &[], &["region"], 4096));
        assert_eq!(
            asked["properties"]["server"]["oneOf"][0]["properties"]["variables"],
            json!({
                "type": "object",
                "properties": {
                    "region": {"type": "string", "enum": ["eu", "us"], "default": "us"},
                    "stage": {"type": "string", "default": "v1"}
                },
                "required": ["region"],
                "additionalProperties": false
            })
        );
        // Each branch is closed, so a `server` merged from two satisfies none.
        assert_eq!(
            with["properties"]["server"]["oneOf"][2]["additionalProperties"],
            json!(false)
        );
        // A base URL of the caller's own is the last branch, and the only one when the
        // server needs it.
        let base = serde_json_compat::from_str::<Value>(BASE_URL).unwrap();
        assert_eq!(with["properties"]["server"]["oneOf"][2], base);
        assert_eq!(
            with["properties"]["server"]["oneOf"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        // Without a base URL, a sole declared server is the whole `server` schema.
        let sole = schema(InvocationError::from(super::server(
            "Choose.",
            Remedy::context("/server").stated(),
            &declared[..1],
            &[],
            &[],
            false,
            4096,
        )));
        assert_eq!(sole["properties"]["server"]["title"], "https://two.test");
        let only = schema(base_url("Supply a base URL.", 4096));
        assert_eq!(only["properties"]["server"], base);
        assert_eq!(only["required"], json!(["server"]));
        assert_eq!(base["required"], json!(["baseUrl"]));
        assert_eq!(base_url("Supply a base URL.", 64).code(), "ERR_REFUSED");
    }
    #[test]
    fn branches_require_their_exact_scheme_sets_after_the_server_applied() {
        let server = r#"{"url":"https://two.test"}"#;
        let mut c = Challenge::new(
            "Choose.",
            Remedy::context("/credentials").stated(),
            Some(server),
            2,
            4096,
        )
        .unwrap();
        let schemes = [("A", secret("A key."))];
        c.branch(
            "A",
            &["A"],
            Some(Credentials {
                origin: "https://two.test",
                schemes: &schemes,
            }),
        )
        .unwrap();
        c.branch("No credentials", &[], None).unwrap();
        let schema = schema(c.finish().unwrap());
        // The server applied is required once, beside the branches.
        assert_eq!(schema["required"], json!(["server"]));
        assert_eq!(
            schema["properties"]["server"],
            json!({"const": {"url": "https://two.test"}})
        );
        assert_eq!(
            schema["oneOf"][0]["required"],
            json!(["security", "credentials"])
        );
        assert_eq!(
            schema["oneOf"][0]["properties"]["security"]["items"]["enum"],
            json!(["A"])
        );
        assert_eq!(
            schema["oneOf"][1],
            json!({"title": "No credentials", "type": "object", "properties": {"security": {"const": []}}, "required": ["security"]})
        );
        // A challenge whose branches were not all written is never offered.
        let mut short = Challenge::new(
            "Choose.",
            Remedy::context("/credentials").stated(),
            None,
            2,
            4096,
        )
        .unwrap();
        short.branch("A", &["A"], None).unwrap();
        assert!(short.finish().is_err());
    }
    #[test]
    fn shared_sign_in_needs_the_same_full_urls_at_the_elected_server() {
        let facts = |endpoints: &[(&'static str, &str)]| crate::security::OAuth2 {
            endpoints: endpoints
                .iter()
                .map(|(k, u)| (*k, (*u).to_owned()))
                .collect(),
            scopes: None,
        };
        let base = "https://a.test/api/";
        let pair = [
            ("authorizationUrl", "https://a.test/t1/authorize"),
            ("tokenUrl", "https://a.test/t1/token"),
        ];
        assert!(established(&facts(&pair), base));
        // Another scheme's relative reference that resolves to the same URL agrees.
        let same = [pair[0], pair[1], ("tokenUrl", "/t1/token")];
        assert!(established(&facts(&same), base));
        // A shared host with another path, an endpoint that does not resolve to a URL the
        // challenge may carry, or a missing endpoint establishes none.
        for endpoints in [
            &[pair[0], pair[1], ("tokenUrl", "https://a.test/t2/token")][..],
            &[pair[0], pair[1], ("authorizationUrl", "t1/authorize")],
            &[
                pair[0],
                pair[1],
                ("authorizationUrl", "http://a.test/t1/authorize"),
            ],
            &[pair[0]],
            &[("refreshUrl", "https://a.test/t1/refresh"), pair[1]],
        ] {
            assert!(!established(&facts(endpoints), base), "{endpoints:?}");
        }
    }
    #[test]
    fn a_large_server_applied_is_written_once() {
        let large = format!(r#"{{"variables":{{"host":"{}"}}}}"#, "h".repeat(20000));
        let mut c = Challenge::new(
            "Choose.",
            Remedy::context("/credentials").stated(),
            Some(&large),
            3,
            1 << 20,
        )
        .unwrap();
        for names in [&["A"][..], &["B"], &[]] {
            c.branch("title", names, None).unwrap();
        }
        let text = c.finish().unwrap().to_json().unwrap().text().to_owned();
        assert_eq!(text.matches(&"h".repeat(20000)).count(), 1);
        assert!(text.len() < 20000 + 4096, "{}", text.len());
    }
}
