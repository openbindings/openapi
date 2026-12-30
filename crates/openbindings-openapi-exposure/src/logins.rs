//! The logins that callers are told of, stated once for the description and the reader. Nothing
//! here checks one.
use crate::{
    At, Edition, Exposed, Exposures, Limit, Refused, Unfit,
    exposed::Slot,
    parameters::{Key, shared},
    schemas::absolute,
    text::Texts,
};
use http::{HeaderName, header::COOKIE, request::Parts};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SCHEMES: &str = "#/components/securitySchemes/";

/// The logins of a whole set of operations, for [`Exposures::logins`]. All of it is published,
/// so it holds no secret, and none of it is checked.
#[derive(Clone, Debug, Default)]
pub struct Logins {
    /// Every OpenAPI Security Scheme Object by its name.
    pub schemes: BTreeMap<String, Value>,
    /// What a caller needs where an operation does not say it by [`crate::Place::security`]:
    /// OpenAPI Security Requirement Objects, such as `{"login": ["orders:read"]}`, of which it
    /// needs one.
    pub security: Vec<Value>,
}

impl Logins {
    /// The one login of every operation, without scopes: a Security Scheme Object and its name.
    pub fn one(name: impl Into<String>, scheme: Value) -> Self {
        let name = name.into();
        Self {
            security: vec![json!({&*name: []})],
            schemes: [(name, scheme)].into(),
        }
    }

    /// The scheme of this name, once references are followed. Nothing where it stands
    /// outside the description.
    pub(crate) fn scheme(&self, name: &str) -> Result<Option<&Value>, Unfit> {
        let mut name = name;
        for _ in 0..=self.schemes.len() {
            let Some(scheme) = self.schemes.get(name) else {
                break;
            };
            let Some(target) = scheme.get("$ref") else {
                return Ok(Some(scheme));
            };
            let target = target.as_str().unwrap_or_default();
            if absolute(target) {
                return Ok(None);
            }
            name = target.strip_prefix(SCHEMES).unwrap_or_default();
        }
        Err(Unfit::all(
            Limit::Mapping,
            "a security scheme is a reference that leads to no stated scheme",
        ))
    }
    /// Whether a scheme stands outside the description, where nothing here reads it.
    pub(crate) fn far(&self, name: &str) -> bool {
        match self.schemes.contains_key(name) {
            true => matches!(self.scheme(name), Ok(None)),
            false => absolute(name),
        }
    }
    /// What a caller of an operation needs: one of these.
    pub(crate) fn requirements<'a>(&'a self, one: &'a Exposed) -> &'a [Value] {
        one.place.security.as_deref().unwrap_or(&self.security)
    }
    /// The API keys that a caller of an operation can need, each with the name of its scheme.
    fn keys<'a>(&'a self, one: &'a Exposed) -> impl Iterator<Item = (&'a String, &'a Value)> {
        let all = self.requirements(one).iter().filter_map(Value::as_object);
        let named = all.flat_map(|requirement| requirement.keys());
        named.filter_map(|name| {
            let scheme = self.scheme(name).ok().flatten()?;
            (scheme["type"] == "apiKey").then_some((name, scheme))
        })
    }

    /// Every reason why this edition cannot say these logins, or why a request could not
    /// carry them.
    pub(crate) fn wrong(&self, all: &[Exposed], edition: Edition) -> Vec<Unfit> {
        let mut wrong = vec![];
        for (name, scheme) in &self.schemes {
            let mut no = |limit, why: &str| {
                wrong.push(Unfit::all(
                    limit,
                    format!("the security scheme {name} {why}"),
                ));
            };
            let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
            if name.is_empty() || !name.bytes().all(plain) {
                let why = "needs another name, of letters, digits, ., _ and - only";
                no(Limit::OpenApi, why);
            }
            if !scheme.is_object() {
                no(Limit::Mapping, "is no object");
            }
            if let Some(field) = new_field(scheme).filter(|_| edition == Edition::V31) {
                let why = format!("has {field}, which only OpenAPI 3.2 has");
                no(Limit::OpenApi, &why);
            }
            let places = ["query", "header", "cookie"].map(Value::from);
            let whole = scheme["name"].is_string() && places.contains(&scheme["in"]);
            if scheme["type"] == "apiKey" && !whole {
                let why = "is an API key, so it needs a name, and in as query, header or cookie";
                no(Limit::Mapping, why);
            }
            if let Some(why) = lacks(scheme) {
                no(Limit::Mapping, &why);
            }
            // Both names are tokens, in the kind too (OA31-098). A name in the query is free.
            for (at, what) in [("header", "header field"), ("cookie", "cookie")] {
                let name = scheme["name"].as_str().filter(|_| scheme["in"] == at);
                if name.is_some_and(|it| HeaderName::from_bytes(it.as_bytes()).is_err()) {
                    no(
                        Limit::Mapping,
                        &format!("has a name that no {what} can have"),
                    );
                }
            }
            wrong.extend(self.scheme(name).err());
        }
        if let Err((limit, why)) = self.check_names(&self.security, edition) {
            wrong.push(Unfit::all(limit, format!("the address {why}")));
        }
        for one in all {
            let own = one.place.security.as_deref().unwrap_or_default();
            let checked = self.check_names(own, edition);
            if let Err((limit, why)) = checked.and_then(|()| self.check_keys(one)) {
                wrong.push(Unfit::new(&one.key, limit, why));
            }
        }
        wrong
    }

    /// Each requirement is an object of lists of texts, and names schemes that are there.
    fn check_names(&self, all: &[Value], edition: Edition) -> Result<(), (Limit, String)> {
        for requirement in all {
            let scopes = |it: &Value| {
                let all = it.as_array();
                all.is_some_and(|all| all.iter().all(Value::is_string))
            };
            let Some(named) = requirement.as_object().filter(|it| it.values().all(scopes)) else {
                let why = "has a security requirement that is no object with a list of texts for each scheme";
                return Err((Limit::Mapping, why.into()));
            };
            for name in named.keys() {
                // OpenAPI 3.2 also takes the URI of a scheme in another document.
                let far = edition != Edition::V31 && absolute(name);
                if !self.schemes.contains_key(name) && !far {
                    let why = format!("needs the security scheme {name}, which is not stated");
                    return Err((Limit::Mapping, why));
                }
            }
        }
        Ok(())
    }

    /// The API keys of an operation at one place in its requests, each once.
    fn at(&self, one: &Exposed, at: At) -> Vec<Key> {
        let mut keys = Vec::new();
        for (scheme, key) in self.keys(one).filter(|(_, key)| key["in"] == at.name()) {
            let key = Key {
                scheme: scheme.clone(),
                name: key["name"].as_str().unwrap_or_default().to_owned(),
            };
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    /// A key has a place of its own. The reader takes a key first, so a member that the same
    /// pair could carry would be lost.
    fn check_keys(&self, one: &Exposed) -> Result<(), (Limit, String)> {
        let no = |why: String| Err((Limit::Mapping, why));
        let named = self.requirements(one).iter().filter_map(Value::as_object);
        let near = |slot: &&Slot| matches!(slot.at, At::Query | At::Header | At::Cookie);
        let near: Vec<_> = (one.slots.iter().filter(near))
            .map(|slot| format!("{} in the {}", slot.wire, slot.at.name()))
            .collect();
        let mut named = named.flat_map(|it| it.keys());
        if let Some(name) = named.find(|name| !near.is_empty() && self.far(name)) {
            return no(format!(
                "the security scheme {name} stands outside the description. It could be an API key that also supplies {}. State the scheme itself in Logins::schemes",
                near.join(" or ")
            ));
        }
        for Key { scheme, name } in self.at(one, At::Header) {
            let crumb = one.slots.iter().find(|slot| slot.at == At::Cookie);
            if let Some(slot) = crumb.filter(|_| name.eq_ignore_ascii_case("cookie")) {
                return no(format!(
                    "{} is a cookie, and the security scheme {scheme} has the whole Cookie field as its key",
                    slot.member
                ));
            }
            let same =
                |slot: &&Slot| slot.at == At::Header && slot.wire.eq_ignore_ascii_case(&name);
            if one.slots.iter().any(|slot| same(&slot)) {
                return no(format!("the header field {name} has two uses"));
            }
        }
        for at in [At::Query, At::Cookie] {
            let keys = self.at(one, at);
            for Key { scheme, name } in keys.iter().filter(|_| at == At::Query) {
                if let Some(slot) = one.slots.iter().find(|slot| slot.codec.whole) {
                    return no(format!(
                        "{} is the whole query, so the security scheme {scheme} cannot have its key {name} there",
                        slot.member
                    ));
                }
                if one.fixed.iter().any(|(fixed, _)| fixed == name) {
                    return no(format!("the parameter {name} has two uses"));
                }
            }
            if let Some(Err(why)) = beside(&one.slots, at, &keys).find(Result::is_err) {
                return no(why);
            }
        }
        Ok(())
    }

    /// The objects that do not name a key and do not exclude its name either: each member with
    /// that key.
    pub(crate) fn open(&self, one: &Exposed) -> Vec<(String, Key)> {
        let mut open = Vec::new();
        for at in [At::Query, At::Cookie] {
            let keys = self.at(one, at);
            let beside = shared(&one.slots, at, &keys).filter(|(.., taken)| !*taken);
            open.extend(beside.map(|(slot, key, _)| (slot.member.clone(), key.clone())));
        }
        open
    }
    fn notes(&self, all: &[Exposed]) -> Vec<String> {
        let mut notes = Vec::new();
        for one in all {
            for at in [At::Query, At::Cookie] {
                let keys = self.at(one, at);
                let open = beside(&one.slots, at, &keys).filter_map(Result::ok);
                notes.extend(open.map(|note| format!("{}: {note}", one.key)));
            }
        }
        notes
    }
}

/// Members beside a key that a pair of its name could also belong to: a note where the pair is
/// the key, and otherwise why nobody could tell.
pub(crate) fn beside<'a>(
    slots: &'a [Slot],
    at: At,
    keys: &'a [Key],
) -> impl Iterator<Item = Result<String, String>> + 'a {
    shared(slots, at, keys).map(move |(slot, Key { scheme, name }, taken)| {
        let member = &slot.member;
        if !taken {
            return Ok(format!(
                "{member} is an object that says nothing of a member {name}. A caller's member of that name arrives as the key of the security scheme {scheme}, and not in the input"
            ));
        }
        if !matches!(slot.value, Texts::Object(_)) {
            return Err(format!("the parameter {name} has two uses"));
        }
        Err(format!(
            "{member} is an object whose members have names of their own in the {}, and {name} can be one of them. It is also where the security scheme {scheme} has its key, and a request does not say which it is",
            at.name()
        ))
    })
}

/// A field that OpenAPI requires of a Security Scheme Object and that is not there.
fn lacks(scheme: &Value) -> Option<String> {
    if !scheme.is_object() || scheme.get("$ref").is_some() {
        return None;
    }
    let field = match scheme["type"].as_str() {
        Some("apiKey" | "mutualTLS") => return None,
        Some("http") => "scheme",
        Some("oauth2") => "flows",
        Some("openIdConnect") => "openIdConnectUrl",
        _ => {
            let why = "needs a type: apiKey, http, mutualTLS, oauth2 or openIdConnect";
            return Some(why.into());
        }
    };
    let there = scheme.get(field).is_some();
    (!there).then(|| format!("has no {field}, which its type needs"))
}

/// Refuses a request that has a key twice in the header or in its cookies. A key in the query
/// is read with the query.
pub(crate) fn once(keys: &[(At, Key)], request: &Parts) -> Result<(), Refused> {
    for (at, Key { name, .. }) in keys {
        let times = match at {
            At::Cookie => crumbs(request).filter(|it| *it == name.as_bytes()).count(),
            // A client may send its cookies as several lines, and all of them are the one key.
            _ if name.eq_ignore_ascii_case("cookie") => 1,
            _ => request.headers.get_all(&**name).iter().count(),
        };
        if times > 1 {
            let why = format!("{name} in the {} is there twice", at.name());
            return Err(Refused::new(*at, why));
        }
    }
    Ok(())
}
/// The name of each cookie. A client may send several lines of them.
fn crumbs(request: &Parts) -> impl Iterator<Item = &[u8]> {
    let lines = request.headers.get_all(COOKIE).iter();
    let all = lines.flat_map(|line| line.as_bytes().split(|octet| *octet == b';'));
    all.filter_map(|crumb| {
        let crumb = crumb.trim_ascii();
        let end = crumb.iter().position(|octet| *octet == b'=')?;
        Some(&crumb[..end])
    })
}

/// A field of a Security Scheme Object that OpenAPI 3.2 added.
fn new_field(scheme: &Value) -> Option<&'static str> {
    let own = ["deprecated", "oauth2MetadataUrl"];
    let own = own.into_iter().find(|field| scheme.get(field).is_some());
    let flow = "deviceAuthorization";
    own.or_else(|| scheme.get("flows")?.get(flow).map(|_| flow))
}

impl Exposures {
    /// States the logins of these operations, for the descriptions and for the reading of
    /// requests alike. It gives every reason at once why they cannot be so. An API key in the
    /// query of an operation is then no member of its input, and [`Exposed::query_keys`] has
    /// it. A request with one key twice, wherever it stands, is refused. A second call replaces
    /// the first.
    pub fn logins(mut self, logins: Logins) -> Result<Self, Vec<Unfit>> {
        // The newest edition says the most. `describe_for` asks again for its own.
        let wrong = logins.wrong(&self.all, Edition::V32);
        if !wrong.is_empty() {
            return Err(wrong);
        }
        let before = self.logins.notes(&self.all);
        self.notes.retain(|note| !before.contains(note));
        self.notes.extend(logins.notes(&self.all));
        for one in &mut self.all {
            one.keys = logins.at(one, At::Query);
            let others = [At::Header, At::Cookie].map(|at| (at, logins.at(one, at)));
            let others = others.into_iter();
            one.other_keys = others
                .flat_map(|(at, keys)| keys.into_iter().map(move |key| (at, key)))
                .collect();
        }
        self.logins = logins;
        Ok(self)
    }
}
