//! Context challenges: the `{message, schema}` carrier of the pinned context interface,
//! whose schema describes the context object the next attempt supplies.
//!
//! The kinds read two context members: `credentials`, keyed by security scheme name, and
//! `configuration`, keyed by configuration point. A challenge's schema asks for exactly
//! the members still missing and leaves every other member open, so a caller adds them
//! to the context it already supplied. Alternatives are titled `oneOf` branches.
//!
//! Security challenges are written incrementally through a writer bounded by
//! `Options.result_bytes`: no repeated-origin tree is built first, and no truncated
//! challenge is ever returned as a usable alternative.
use openbindings::JsonValue;
use openbindings_invocation::{ContextChallenge, InvocationError};
use serde_json_compat::{Value, json};

/// A challenge for one configuration point whose value, or whose `member`, is one of
/// `choices`.
pub(crate) fn choice(
    message: &str,
    point: &str,
    member: Option<&str>,
    choices: &[&str],
) -> InvocationError {
    let mut value = json!({"type": "string", "enum": choices});
    if let Some(member) = member {
        value = json!({"type": "object", "properties": {member: value}, "required": [member]});
    }
    let schema = json!({
        "type": "object",
        "properties": {"configuration": {
            "type": "object",
            "properties": {point: value},
            "required": [point]
        }},
        "required": ["configuration"]
    });
    finish(&json!({"message": message, "schema": schema}).to_string())
}

fn finish(text: &str) -> InvocationError {
    JsonValue::parse(text)
        .ok()
        .and_then(|v| ContextChallenge::try_from(v).ok())
        .map(InvocationError::challenge)
        .unwrap_or_else(InvocationError::refused)
}

/// What one branch asks for at the security point.
pub(crate) enum Security<'a> {
    /// Nothing at the point.
    Nothing,
    /// The exact set of scheme names at `schemes`; empty selects the anonymous alternative.
    Schemes(&'a [&'a str]),
    /// A grant at `origins` for each named scheme, exemplified by the destination origin.
    Origins(&'a [&'a str], &'a str),
}

/// A security challenge under construction: one titled branch per alternative.
pub(crate) struct Challenge {
    writer: Bounded,
    branches: usize,
    written: usize,
}
impl Challenge {
    /// Begin a challenge with `branches` alternatives within `limit` bytes.
    pub fn new(message: &str, branches: usize, limit: usize) -> Result<Self, InvocationError> {
        let mut writer = Bounded::new(limit);
        writer.raw("{\"message\":")?;
        writer.string(message)?;
        writer.raw(",\"schema\":")?;
        if branches > 1 {
            writer.raw("{\"oneOf\":[")?;
        }
        Ok(Self {
            writer,
            branches,
            written: 0,
        })
    }
    /// One alternative: the credentials it still needs, each with its description, and
    /// what it needs at the security `point`.
    pub fn branch(
        &mut self,
        title: &str,
        credentials: &[(&str, &str)],
        point: &str,
        security: Security<'_>,
    ) -> Result<(), InvocationError> {
        if self.written > 0 {
            self.writer.raw(",")?;
        }
        self.written += 1;
        let w = &mut self.writer;
        w.raw("{\"title\":")?;
        w.string(title)?;
        w.raw(",\"type\":\"object\",\"properties\":{")?;
        let mut required = Vec::with_capacity(2);
        if !credentials.is_empty() {
            w.credentials(credentials)?;
            required.push("credentials");
        }
        if !matches!(security, Security::Nothing) {
            if !required.is_empty() {
                w.raw(",")?;
            }
            w.configuration(point, security)?;
            required.push("configuration");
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
        let v = JsonValue::parse(self.writer.text()?).map_err(|_| InvocationError::refused())?;
        ContextChallenge::try_from(v)
            .map(InvocationError::challenge)
            .map_err(|_| InvocationError::refused())
    }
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
    fn raw(&mut self, s: &str) -> Result<(), InvocationError> {
        std::io::Write::write_all(self, s.as_bytes()).map_err(|_| InvocationError::refused())
    }
    fn string(&mut self, s: &str) -> Result<(), InvocationError> {
        serde_json_compat::to_writer(self, s).map_err(|_| InvocationError::refused())
    }
    fn value(&mut self, v: &Value) -> Result<(), InvocationError> {
        serde_json_compat::to_writer(self, v).map_err(|_| InvocationError::refused())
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
    /// `"credentials"`: each named secret string, all required.
    fn credentials(&mut self, credentials: &[(&str, &str)]) -> Result<(), InvocationError> {
        self.raw("\"credentials\":{\"type\":\"object\",\"properties\":{")?;
        for (i, (name, description)) in credentials.iter().enumerate() {
            if i > 0 {
                self.raw(",")?;
            }
            self.string(name)?;
            self.raw(":{\"type\":\"string\",\"writeOnly\":true,\"description\":")?;
            self.string(description)?;
            self.raw("}")?;
        }
        self.raw("},\"required\":")?;
        self.list(credentials.iter().map(|(name, _)| *name))?;
        self.raw("}")
    }
    /// `"configuration"`, holding the security point with what this branch needs there.
    fn configuration(
        &mut self,
        point: &str,
        security: Security<'_>,
    ) -> Result<(), InvocationError> {
        self.raw("\"configuration\":{\"type\":\"object\",\"properties\":{")?;
        self.string(point)?;
        self.raw(":{\"type\":\"object\",\"properties\":{")?;
        let member = match security {
            Security::Schemes(names) => {
                self.raw("\"schemes\":")?;
                self.schemes(names)?;
                "schemes"
            }
            Security::Origins(names, origin) => {
                self.origins(names, origin)?;
                "origins"
            }
            Security::Nothing => return Err(InvocationError::refused()),
        };
        self.raw("},\"required\":")?;
        self.list([member])?;
        self.raw("}},\"required\":")?;
        self.list([point])?;
        self.raw("}")
    }
    /// The schema of an exact set of scheme names.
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
    /// `"origins"`: a grant for each named scheme, every one required.
    fn origins(&mut self, names: &[&str], origin: &str) -> Result<(), InvocationError> {
        self.raw("\"origins\":{\"type\":\"object\",\"properties\":{")?;
        for (i, name) in names.iter().enumerate() {
            if i > 0 {
                self.raw(",")?;
            }
            self.string(name)?;
            self.raw(":{\"type\":\"array\",\"minItems\":1,\"items\":{\"type\":\"string\"},\"description\":\"Origins approved to receive this credential, as scheme://host:port. The example is this request's destination; approving it is the caller's decision.\",\"examples\":[")?;
            self.value(&json!([origin]))?;
            self.raw("]}")?;
        }
        self.raw("},\"required\":")?;
        self.list(names.iter().copied())?;
        self.raw("}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn challenge(limit: usize) -> Result<InvocationError, InvocationError> {
        let mut c = Challenge::new("Supply a token.", 1, limit)?;
        c.branch(
            "Token",
            &[("Token", "A bearer token.")],
            "point",
            Security::Nothing,
        )?;
        c.finish()
    }
    #[test]
    fn exact_challenge_budget_and_one_over() {
        let e = challenge(4096).unwrap();
        let full = e.to_json().unwrap();
        let n = full.get("data").expect("challenge data").text().len();
        assert!(challenge(n).is_ok());
        assert_eq!(challenge(n - 1).unwrap_err().code(), "ERR_REFUSED");
    }
    #[test]
    fn repeated_origins_stop_at_the_incremental_limit() {
        let origin = format!("https://{}.test", "a".repeat(32000));
        let mut w = Bounded::new(65536);
        w.origins(&["One", "Two"], &origin).unwrap();
        assert!(w.origins(&["Three"], &origin).is_err());
        assert!(w.bytes.len() <= 65536);
    }
    #[test]
    fn branches_are_titled_alternatives_of_the_context_to_supply() {
        let mut c = Challenge::new("Choose.", 2, 4096).unwrap();
        c.branch("A", &[], "p", Security::Schemes(&["A"])).unwrap();
        c.branch("No credentials", &[], "p", Security::Schemes(&[]))
            .unwrap();
        let data = c.finish().unwrap().context_required().unwrap();
        let schema: Value =
            serde_json_compat::from_str(data.value().value().get("schema").unwrap().text())
                .unwrap();
        let point =
            |i: usize| schema["oneOf"][i]["properties"]["configuration"]["properties"]["p"].clone();
        assert_eq!(schema["oneOf"][0]["title"], "A");
        assert_eq!(
            point(0)["properties"]["schemes"]["items"]["enum"],
            json!(["A"])
        );
        assert_eq!(point(1)["properties"]["schemes"], json!({"const": []}));
        // A challenge whose branches were not all written is never offered.
        let mut short = Challenge::new("Choose.", 2, 4096).unwrap();
        short
            .branch("A", &[], "p", Security::Schemes(&["A"]))
            .unwrap();
        assert!(short.finish().is_err());
    }
}
