//! Context challenges: the `{message, schema}` carrier of the pinned context interface.
//!
//! A challenge's schema describes the whole context object the next attempt supplies,
//! since nothing outside it should be supplied: each configuration point this attempt
//! already used, unchanged, and everything the step that challenges needs. The kinds read
//! two context members: `credentials`, keyed by security scheme name, and
//! `configuration`, keyed by configuration point. Alternatives are titled `oneOf`
//! branches, and each requires its own exact scheme set, so no answer satisfies two. The
//! points already used are required once, beside the branches, so a large supplied value
//! is not repeated in each.
//!
//! Every challenge is written incrementally through a writer bounded by
//! `Options.result_bytes`: no repeated-origin tree is built first, and no truncated
//! challenge is ever returned as a usable alternative.
use openbindings::{JsonRef, JsonValue};
use openbindings_invocation::{ContextChallenge, InvocationError};

/// What a challenge asks for at one configuration point.
pub(crate) enum Point<'a> {
    /// The value this attempt read there, supplied again unchanged.
    Same(JsonRef<'a>),
    /// An object whose `url` is one of these declared server URLs.
    Server(&'a [&'a str]),
    /// One of these declared request media keys.
    Media(&'a [&'a str]),
    /// This exact set of scheme names, empty for the anonymous alternative, and a grant
    /// for each scheme, exemplified by the destination origin.
    Security(&'a [&'a str], &'a str),
}

/// A challenge under construction: one titled branch per alternative.
pub(crate) struct Challenge<'u> {
    writer: Bounded,
    /// The points the attempt already used, each asked for again unchanged.
    used: &'u [(&'u str, Point<'u>)],
    branches: usize,
    written: usize,
}
impl<'u> Challenge<'u> {
    /// Begin a challenge with `branches` alternatives within `limit` bytes. With several,
    /// the points already `used` are required once, beside the `oneOf`; a single
    /// alternative is the whole schema and requires them itself.
    pub fn new(
        message: &str,
        used: &'u [(&'u str, Point<'u>)],
        branches: usize,
        limit: usize,
    ) -> Result<Self, InvocationError> {
        let mut writer = Bounded::new(limit);
        writer.raw("{\"message\":")?;
        writer.string(message)?;
        writer.raw(",\"schema\":{")?;
        if branches > 1 {
            if !used.is_empty() {
                writer.raw("\"type\":\"object\",\"properties\":{")?;
                writer.configuration(used.iter())?;
                writer.raw("},\"required\":[\"configuration\"],")?;
            }
            writer.raw("\"oneOf\":[")?;
        }
        Ok(Self {
            writer,
            used,
            branches,
            written: 0,
        })
    }
    /// One alternative: the credentials it needs, each with its description, and what it
    /// needs at each configuration point, all required.
    pub fn branch(
        &mut self,
        title: Option<&str>,
        credentials: &[(&str, &str)],
        points: &[(&str, Point<'_>)],
    ) -> Result<(), InvocationError> {
        if self.written > 0 {
            self.writer.raw(",")?;
        }
        self.written += 1;
        let used = if self.branches == 1 { self.used } else { &[] };
        let w = &mut self.writer;
        if self.branches > 1 {
            w.raw("{")?;
        }
        if let Some(title) = title {
            w.raw("\"title\":")?;
            w.string(title)?;
            w.raw(",")?;
        }
        w.raw("\"type\":\"object\",\"properties\":{")?;
        let mut required = Vec::with_capacity(2);
        if !credentials.is_empty() {
            w.credentials(credentials)?;
            required.push("credentials");
        }
        if !used.is_empty() || !points.is_empty() {
            if !required.is_empty() {
                w.raw(",")?;
            }
            w.configuration(used.iter().chain(points))?;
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

/// A challenge with one alternative that asks for configuration alone: the points already
/// `used`, then the choice this attempt needs.
pub(crate) fn configuration(
    message: &str,
    used: &[(&str, Point<'_>)],
    choice: (&str, Point<'_>),
    limit: usize,
) -> InvocationError {
    let built = Challenge::new(message, used, 1, limit).and_then(|mut challenge| {
        challenge.branch(None, &[], &[choice])?;
        challenge.finish()
    });
    match built {
        Ok(challenge) | Err(challenge) => challenge,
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
    /// `"configuration"`: each point with what it needs there, all required.
    fn configuration<'p>(
        &mut self,
        points: impl Iterator<Item = &'p (&'p str, Point<'p>)> + Clone,
    ) -> Result<(), InvocationError> {
        self.raw("\"configuration\":{\"type\":\"object\",\"properties\":{")?;
        for (i, (name, point)) in points.clone().enumerate() {
            if i > 0 {
                self.raw(",")?;
            }
            self.string(name)?;
            self.raw(":")?;
            self.point(point)?;
        }
        self.raw("},\"required\":")?;
        self.list(points.map(|(name, _)| *name))?;
        self.raw("}")
    }
    fn point(&mut self, point: &Point<'_>) -> Result<(), InvocationError> {
        match point {
            Point::Same(value) => {
                self.raw("{\"const\":")?;
                self.raw(value.text())?;
                self.raw("}")
            }
            Point::Server(urls) => {
                self.raw("{\"type\":\"object\",\"properties\":{\"url\":")?;
                self.choice(urls)?;
                self.raw("},\"required\":[\"url\"]}")
            }
            Point::Media(keys) => self.choice(keys),
            Point::Security(names, origin) => {
                self.raw("{\"type\":\"object\",\"properties\":{\"schemes\":")?;
                self.schemes(names)?;
                if names.is_empty() {
                    return self.raw("},\"required\":[\"schemes\"]}");
                }
                self.raw(",")?;
                self.origins(names, origin)?;
                self.raw("},\"required\":[\"schemes\",\"origins\"]}")
            }
        }
    }
    /// A string that is one of `choices`.
    fn choice(&mut self, choices: &[&str]) -> Result<(), InvocationError> {
        self.raw("{\"type\":\"string\",\"enum\":")?;
        self.list(choices.iter().copied())?;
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
            self.raw(":{\"type\":\"array\",\"minItems\":1,\"items\":{\"type\":\"string\"},\"description\":\"Origins approved to receive this credential, as scheme://host:port. The example is this request's destination; approving it is the caller's decision.\",\"examples\":[[")?;
            self.string(origin)?;
            self.raw("]]}")?;
        }
        self.raw("},\"required\":")?;
        self.list(names.iter().copied())?;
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
    fn challenge(limit: usize) -> Result<InvocationError, InvocationError> {
        let mut c = Challenge::new("Supply a token.", &[], 1, limit)?;
        c.branch(
            Some("Token"),
            &[("Token", "A bearer token.")],
            &[("point", Point::Security(&["Token"], "https://a.test:443"))],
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
    fn configuration_challenges_are_bounded_too() {
        let urls = ["https://one.test", "https://two.test"];
        let choice = || ("server", Point::Server(&urls));
        assert_eq!(
            configuration("Choose.", &[], choice(), 4096).code(),
            "CONTEXT_REQUIRED"
        );
        assert_eq!(
            configuration("Choose.", &[], choice(), 64).code(),
            "ERR_REFUSED"
        );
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
    fn branches_require_their_exact_scheme_sets_after_the_points_already_used() {
        let value = JsonValue::parse(r#"{"url":"https://two.test"}"#).unwrap();
        let used = [("server", Point::Same(value.view()))];
        let mut c = Challenge::new("Choose.", &used, 2, 4096).unwrap();
        for names in [&["A"][..], &[]] {
            let points = [("security", Point::Security(names, "https://two.test:443"))];
            let credentials: Vec<_> = names.iter().map(|n| (*n, "A key.")).collect();
            c.branch(Some("title"), &credentials, &points).unwrap();
        }
        let schema = schema(c.finish().unwrap());
        // The point already used is required once, beside the branches.
        assert_eq!(schema["required"], json!(["configuration"]));
        assert_eq!(
            schema["properties"]["configuration"],
            json!({
                "type": "object",
                "properties": {"server": {"const": {"url": "https://two.test"}}},
                "required": ["server"]
            })
        );
        let configuration = |i: usize| schema["oneOf"][i]["properties"]["configuration"].clone();
        assert_eq!(configuration(0)["required"], json!(["security"]));
        let security = configuration(0)["properties"]["security"].clone();
        assert_eq!(security["required"], json!(["schemes", "origins"]));
        assert_eq!(
            security["properties"]["schemes"]["items"]["enum"],
            json!(["A"])
        );
        assert_eq!(
            schema["oneOf"][0]["required"],
            json!(["credentials", "configuration"])
        );
        let anonymous = configuration(1)["properties"]["security"].clone();
        assert_eq!(
            anonymous,
            json!({"type": "object", "properties": {"schemes": {"const": []}}, "required": ["schemes"]})
        );
        assert_eq!(schema["oneOf"][1]["required"], json!(["configuration"]));
        // A challenge whose branches were not all written is never offered.
        let mut short = Challenge::new("Choose.", &[], 2, 4096).unwrap();
        short.branch(Some("A"), &[], &[]).unwrap();
        assert!(short.finish().is_err());
    }
    #[test]
    fn a_large_point_already_used_is_written_once() {
        let large = format!(r#"{{"variables":{{"host":"{}"}}}}"#, "h".repeat(20000));
        let value = JsonValue::parse(&large).unwrap();
        let used = [("server", Point::Same(value.view()))];
        let mut c = Challenge::new("Choose.", &used, 3, 1 << 20).unwrap();
        for names in [&["A"][..], &["B"], &[]] {
            let points = [("security", Point::Security(names, "https://h.test:443"))];
            c.branch(Some("title"), &[], &points).unwrap();
        }
        let text = c.finish().unwrap().to_json().unwrap().text().to_owned();
        assert_eq!(text.matches(&"h".repeat(20000)).count(), 1);
        assert!(text.len() < 20000 + 4096, "{}", text.len());
    }
}
