//! What else a source says of the addresses around a mounted one.
use super::compare::STEPS;
use crate::{
    Exposed,
    exposed::has_field,
    text::{common, decoded, fields, one_path, same},
};
use http::Method;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

const METHODS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

/// A path of a source, whether or not a binding of it is mounted.
pub(super) struct Sibling {
    pub key: String,
    /// The key without a query or a fragment.
    path: String,
    methods: BTreeMap<String, Rc<Servers>>,
    /// Why its methods are not known, where that is so. It can then have any of them.
    unread: Option<&'static str>,
    inherited: Rc<Servers>,
}

/// What the servers of an operation put before its path.
pub(super) struct Servers {
    prefixes: Result<BTreeSet<String>, String>,
    single: bool,
    /// The variables that the URLs use, with their declarations.
    pub variables: BTreeMap<String, Value>,
    /// Which of them were taken at their default in the path of a URL.
    pub defaults: BTreeMap<String, String>,
}

/// An object and what it refers to, one after the other, and why the last reference is not
/// followed. Nothing is fetched.
pub(super) fn chain<'a>(
    root: &'a Value,
    first: &'a Value,
) -> (Vec<&'a Value>, Option<&'static str>) {
    let mut found = vec![first];
    let mut at = first;
    while let Some(target) = at.get("$ref") {
        let pointer = target.as_str().and_then(|it| it.strip_prefix('#'));
        let Some(pointer) = pointer.and_then(decoded) else {
            return (found, Some("it stands outside this source"));
        };
        let Some(next) = root.pointer(&pointer) else {
            return (found, Some("its reference leads nowhere"));
        };
        if found.len() == STEPS {
            return (found, Some("its references do not end"));
        }
        found.push(next);
        at = next;
    }
    (found, None)
}

// Delimiters in a parameter name and percent-encoded data are not
// delimiters of the request target.
pub(super) fn wire_path(key: &str) -> &str {
    let mut inside = false;
    for (i, c) in key.char_indices() {
        match c {
            '{' => inside = true,
            '}' => inside = false,
            '?' | '#' if !inside => return &key[..i],
            _ => (),
        }
    }
    key
}

/// Every path of a source. `stated` are the author's values for server variables.
pub(super) fn siblings(root: &Value, stated: &BTreeMap<String, String>) -> Vec<Sibling> {
    let mut lists = Lists {
        root,
        stated,
        read: BTreeMap::new(),
    };
    let mut all = Vec::new();
    for (key, item) in root["paths"].as_object().into_iter().flatten() {
        if !key.starts_with('/') {
            continue;
        }
        let (items, unread) = chain(root, item);
        let mut methods = BTreeMap::new();
        for item in &items {
            let fixed = METHODS.iter().filter_map(|name| {
                let operation = item.get(*name)?;
                Some((name.to_ascii_uppercase(), operation))
            });
            let more = item.get("additionalOperations").and_then(Value::as_object);
            // A method that has a field cannot stand there, and CONNECT never can. Such an entry
            // says nothing, so callers send none of its requests (OA32-013).
            let more = more.into_iter().flatten();
            let more = more.filter(|(name, _)| {
                Method::from_bytes(name.as_bytes()).is_ok_and(|it| it != Method::CONNECT)
                    && !has_field(name)
            });
            for (name, operation) in fixed.chain(more.map(|(name, it)| (name.clone(), it))) {
                let scopes = std::iter::once(operation).chain(items.iter().copied());
                methods.entry(name).or_insert_with(|| lists.of(scopes));
            }
        }
        all.push(Sibling {
            key: key.clone(),
            path: wire_path(key).to_owned(),
            methods,
            unread,
            inherited: lists.of(items.iter().copied()),
        });
    }
    all
}

/// The server lists of a source. Most operations have one in common, so each is read once.
struct Lists<'a> {
    root: &'a Value,
    stated: &'a BTreeMap<String, String>,
    read: BTreeMap<usize, Rc<Servers>>,
}
impl<'a> Lists<'a> {
    /// The list that applies, looked for from the inside out.
    fn of(&mut self, scopes: impl Iterator<Item = &'a Value>) -> Rc<Servers> {
        // OA31-087. Empty operation and path lists inherit. Only the root
        // defaults to /, and a malformed list still needs to be rejected.
        let list = scopes
            .filter_map(|scope| scope.get("servers"))
            .find(|list| !list.as_array().is_some_and(Vec::is_empty))
            .or_else(|| self.root.get("servers"));
        let key = list.map_or(0, |list| std::ptr::from_ref(list) as usize);
        let one = self.read.entry(key);
        one.or_insert_with(|| Rc::new(Servers::read(list, self.stated)))
            .clone()
    }
}

impl Sibling {
    pub fn all_servers(&self) -> impl Iterator<Item = &Rc<Servers>> {
        self.methods.values().chain([&self.inherited])
    }
    pub fn servers(&self, method: &str) -> &Rc<Servers> {
        self.methods.get(method).unwrap_or(&self.inherited)
    }
}

/// The other paths that a request for this one can also mean, and what the author should know
/// of them. `own` says that they are in the description of this path.
pub(super) fn around(
    route: &Exposed,
    method: &str,
    base: &Rc<Servers>,
    siblings: &[Sibling],
    own: bool,
) -> Result<(Vec<String>, Vec<String>), String> {
    let (path, key) = (route.path(), route.paths_key());
    let (mut reserved, mut notes) = (vec![], vec![]);
    for other in siblings {
        if own && other.key == key {
            continue;
        }
        // OA31-092: a fixed path keeps a caller from a template only where it declares the
        // same method. With another one, callers do send the template's request.
        if !other.methods.contains_key(method) && other.unread.is_none() {
            continue;
        }
        let fixed = !other.path.contains('{');
        // Comparing relative keys alone can miss a collision at
        // another server prefix. Hosts choose where to mount.
        base.apart(path, other.servers(method), &other.path)?;
        if own && !path.contains('{') && !fixed {
            continue;
        }
        if !fixed && fields(&other.path).is_err() {
            // In 3.2 a parameter name can contain a slash. Only
            // compare complete literal segments before the first
            // expression. Do not split a name into path segments.
            let mut literal = path
                .split('/')
                .zip(other.path.split('/'))
                .take_while(|(_, part)| !part.contains('{'));
            if literal.any(|(a, b)| !a.contains('{') && !same(a, b)) {
                continue;
            }
            return Err(format!("cannot rule out overlap with {}", other.path));
        }
        if one_path(path, &other.path) {
            return Err(format!(
                "every request for {path} also fits {}, which this source describes as well",
                other.key
            ));
        }
        if common(path, &other.path).is_some() {
            reserved.push(other.path.clone());
            if let Some(why) = other.unread {
                notes.push(format!(
                    "the path {} cannot be read ({why}), so a request that also fits it reaches nothing here",
                    other.key
                ));
            }
        }
    }
    Ok((reserved, notes))
}

impl Servers {
    fn read(list: Option<&Value>, stated: &BTreeMap<String, String>) -> Self {
        let mut one = Self {
            prefixes: Ok(BTreeSet::new()),
            single: true,
            variables: BTreeMap::new(),
            defaults: BTreeMap::new(),
        };
        one.prefixes = one.all(list, stated);
        one
    }
    fn all(
        &mut self,
        list: Option<&Value>,
        stated: &BTreeMap<String, String>,
    ) -> Result<BTreeSet<String>, String> {
        let mut found = BTreeSet::new();
        if let Some(list) = list {
            let list = list.as_array().ok_or("missing server list")?;
            self.single = list.len() <= 1;
            for server in list {
                found.insert(self.prefix(server, stated)?);
            }
        }
        if found.is_empty() {
            found.insert(String::new());
        }
        Ok(found)
    }
    /// The path of one server's URL. A variable has the author's value, or else its default,
    /// which OpenAPI sends where nothing else is supplied.
    fn prefix(
        &mut self,
        server: &Value,
        stated: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        let template = server["url"].as_str().ok_or("missing server URL")?;
        // Where the path starts, as far as the text shows. A variable before it can only
        // change the host.
        let start = match template.split_once("://") {
            Some((scheme, rest)) => {
                let host = rest.find('/').unwrap_or(rest.len());
                scheme.len() + 3 + host
            }
            None => 0,
        };
        let (mut url, mut rest, mut at) = (String::new(), template, 0);
        while let Some(open) = rest.find('{') {
            let close = rest[open..].find('}').ok_or("a server URL has an open {")? + open;
            let name = &rest[open + 1..close];
            let declared = &server["variables"][name];
            self.variables.insert(name.to_owned(), declared.clone());
            url.push_str(&rest[..open]);
            match (stated.get(name), declared["default"].as_str()) {
                (Some(value), _) => url.push_str(value),
                (None, Some(value)) => {
                    url.push_str(value);
                    if at + open >= start {
                        self.defaults.insert(name.to_owned(), value.to_owned());
                    }
                }
                (None, None) => {
                    return Err(format!(
                        "the server variable {name} has no default. State it with Mount::server_variable"
                    ));
                }
            }
            at += close + 1;
            rest = &rest[close + 1..];
        }
        url.push_str(rest);
        if url.contains(['{', '}', '?', '#']) {
            return Err(format!("the server URL {template} has more than a path"));
        }
        let uri = url
            .parse::<http::Uri>()
            .map_err(|_| "resolve the server URL before comparing routes")?;
        let prefix = uri.path().strip_suffix('/').unwrap_or(uri.path());
        if (!url.starts_with('/') && (uri.scheme().is_none() || uri.authority().is_none()))
            || (!prefix.is_empty() && fields(prefix).is_err())
        {
            return Err("resolve the public mount paths before comparing routes".into());
        }
        Ok(prefix.to_owned())
    }
    // Even identical lists can put two different relative paths at the
    // same address when callers select different servers. Equal prefixes
    // are already compared by the ordinary relative path rules.
    fn apart(self: &Rc<Self>, one: &str, other: &Rc<Self>, two: &str) -> Result<(), String> {
        if Rc::ptr_eq(self, other) && self.single {
            return Ok(());
        }
        let (left, right) = (self.prefixes.as_ref()?, other.prefixes.as_ref()?);
        for base in left {
            for alternate in right.iter().filter(|it| *it != base) {
                let first = format!("{base}{one}");
                let second = format!("{alternate}{two}");
                if fields(&first).is_err()
                    || fields(&second).is_err()
                    || common(&first, &second).is_some()
                {
                    return Err("the server paths do not distinguish the public routes".into());
                }
            }
        }
        Ok(())
    }
}
