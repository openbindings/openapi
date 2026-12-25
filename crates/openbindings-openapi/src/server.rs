//! Server choice: an operation's effective servers, their variables and relative URLs.
//!
//! This module decides which declaration is used, checks the caller's values before
//! anything is prepared, substitutes the variables and resolves a relative URL, and gives
//! the client the URL Standard's serialization of the result as the request's base URL.
//! Its origin is the destination whose canonical origin keys the request's credentials.
//!
//! Server URLs come from the document and are untrusted, so their analysis is linear in
//! the declarations: each distinct list is analyzed once per prepared source and shared by
//! every operation whose effective list it is, charged to `result_bytes` as it is built,
//! and cancellable between declarations. No expanded template is longer than the client's
//! request-target budget (`Limits::target_bytes`), which the client also refuses. Later
//! declarations of a URL that elect as the first does collapse into it, and a call builds
//! the expansions of the rest within one `target_bytes` budget, so its work does not grow
//! with how often the document repeats a URL.
use crate::analysis::{charge, kept};
use crate::stop::{Stop, quoted, refused_because};
use crate::{Error, ErrorKind, check, context::Destination};
use crate::{Message, Remedy};
use dynamic_openapi_client::{Document, Operation, diagnostics::Code, exact::Value, uri};
use openbindings::{JsonRef, JsonValue, WorkControl};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// One distinct effective server declaration.
pub(crate) struct Server {
    /// The URL exactly as written, which a caller names to choose it.
    pub url: String,
    /// The Server Object's `description`, when it gives one, which a challenge offering
    /// the server carries.
    pub description: Option<String>,
    /// The declared variables by name.
    variables: BTreeMap<String, Variable>,
    /// The base a relative URL resolves against: the location of the document declaring
    /// it, shared by every server of its list. Kept for every template, whose chosen
    /// expansion may be relative.
    base: Option<Arc<str>>,
    /// The base URL sent and its destination, computed once when the URL has no variables.
    target: Option<Destination>,
    /// Whether this implementation can send to this declaration at all.
    usable: bool,
    /// A used variable needs another value for the default expansion to be sent.
    /// Why it cannot, as a refusal says it, when it cannot.
    unusable: &'static str,
    refusal_class: crate::RefusalClass,
    /// The rule that makes this declaration unusable for all variable choices.
    defect_rule: Option<&'static str>,
    defect_pointer: Option<String>,
    defect_variable: Option<String>,
    /// Whether the URL is relative with no base, or resolves against its base to a URL
    /// that is not `http` or `https`: only a base URL of the caller's own can stand for it.
    needs_base: bool,
    /// Whether the URL as written names a scheme other than `http` or `https`, a server the
    /// kinds exclude (OA31-093, OA31-132).
    excluded: bool,
    /// Whether the declaration is in a resource obtained by reference, not the entry
    /// document. Such a server is live input: see [`Server::admits_live`].
    live: bool,
    /// The same written URL has unequal variable declarations.
    ambiguous: bool,
    /// Whether Swagger 2.0's `schemes` declare it, which [`unasked`] elects among.
    pub swagger: bool,
    /// Whether the entry document's retrieval URI gives its scheme or host, so that context
    /// cannot name its origin by `server.url` (OA20-035).
    retrieved: bool,
}
struct Variable {
    default: String,
    /// The values its `enum` allows, each with its position in document order, looked up
    /// by value; `None` when it declares no `enum`.
    allowed: Option<BTreeMap<String, usize>>,
    /// Whether the URL template substitutes it; a declared but unused variable changes nothing.
    used: bool,
}
impl Server {
    pub(crate) fn quoted_url(&self) -> String {
        quoted(&crate::needs::display_uri(&self.url))
    }

    fn failure_message(&self) -> Message {
        let mut message = message!(
            "The server {} cannot be used: {}.",
            self.quoted_url(),
            Message::from(if self.excluded {
                SCHEME_EXCLUDED
            } else {
                self.unusable
            })
        );
        if let Some(name) = &self.defect_variable {
            message.push(&if self.variables.contains_key(name) {
                message!(" The variable is {:?}.", name)
            } else {
                message!(" The undeclared variable is {:?}.", name)
            });
        }
        message
    }

    fn base_url_defect(&self) -> Option<&'static str> {
        (self.defect_rule == Some("OA32-025")).then_some(self.unusable)
    }

    fn defect_remedy(&self) -> Option<crate::Remedy> {
        self.defect_pointer.clone().map(crate::Remedy::description)
    }

    /// A dotted host in the first path segment is a common missing scheme.
    pub fn relative_host(&self) -> bool {
        let first = self.url.split(['/', '?', '#']).next().unwrap_or_default();
        first.contains('.')
            && first.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    }

    /// Whether the URL as written names a scheme other than `http` or `https`, a server the
    /// kinds exclude (OA31-093, OA31-132).
    pub(crate) fn excluded(&self) -> bool {
        self.excluded
    }
    /// What the server retains, apart from the base its list shares.
    fn retained_bytes(&self) -> usize {
        let variables = |declared: &BTreeMap<String, Variable>| {
            let values = declared
                .values()
                .map(|v| v.default.len() + kept(v.allowed.iter().flat_map(BTreeMap::keys), 40));
            kept(declared.keys(), 64) + values.sum::<usize>()
        };
        let target = self.target.as_ref();
        64 + self.url.len()
            + kept(&self.description, 0)
            + kept(&self.defect_pointer, 0)
            + kept(&self.defect_variable, 0)
            + target.map_or(0, |d| d.base.len() + d.canonical.len() + d.client.len())
            + variables(&self.variables)
    }
    /// The server and its URL variables as a challenge offers them.
    pub fn declared(&self) -> crate::challenge::Declared<'_> {
        let variables = self
            .variables
            .iter()
            .filter(|(_, variable)| variable.used)
            .map(|(name, variable)| crate::challenge::Variable {
                name,
                allowed: variable.allowed.as_ref().map(listed),
                default: Some(variable.default.as_str()),
            })
            .collect();
        crate::challenge::Declared {
            url: &self.url,
            description: self.description.as_deref(),
            variables,
        }
    }
    fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables.get(name)
    }
    /// The base URL this choice sends to, as the URL Standard serializes it, and its
    /// destination, in one pass over the URL. A choice whose expansion would be longer than
    /// `target_bytes`, or that resolves to a URL that cannot be sent, names neither.
    pub fn target(&self, choice: &Choice<'_>, target_bytes: usize) -> Result<Destination, Stop> {
        if let Some(target) = &self.target {
            return Ok(target.clone());
        }
        let expanded = substitute(&self.url, |name| self.value(choice, name), target_bytes);
        if let Some((name, defect)) = expanded.as_deref().and_then(|url| {
            uri::server_expansion_defect(&self.url, url, |name| {
                self.value(choice, name).map(|v| v.len())
            })
        }) {
            return Err(refused_because(
                "server-url-unsendable",
                message!(
                    "The server {} expands with variable {:?} to {}.",
                    self.quoted_url(),
                    name,
                    Message::from(expansion_cause(defect))
                ),
                crate::Remedy::context(format!(
                    "/server/variables/{}",
                    crate::request::pointer_token(name)
                )),
            ));
        }
        expanded
            .as_deref()
            .and_then(|url| destination(url, self.base.as_deref()))
            .ok_or_else(|| self.unsendable(target_bytes))
    }
    /// The refusal of a choice of this server whose URL cannot be sent.
    fn unsendable(&self, target_bytes: usize) -> Stop {
        refused_because(
            "server-url-unsendable",
            message!(
                "The server {} with its variable values makes no http or https URL without userinfo, query or fragment, within limits.target_bytes, {} (OA31-091, OA31-093).",
                self.quoted_url(),
                target_bytes
            ),
            crate::Remedy::context("/server/variables"),
        )
    }
    fn value<'a>(&'a self, choice: &Choice<'a>, name: &str) -> Option<Cow<'a, str>> {
        choice.supplied(name).or_else(|| {
            self.variable(name)
                .map(|v| Cow::Borrowed(v.default.as_str()))
        })
    }

    /// Try a plain value in each template position. For an enum, try its
    /// admitted values in the actual URL, keeping each choice for repeated
    /// occurrences. This probes one enum at a time, without multiplying them.
    fn has_sendable_substitution(
        &self,
        base: Option<&str>,
        target_bytes: usize,
        control: &dyn WorkControl,
    ) -> Result<bool, Error> {
        let parts = pieces(&self.url).expect("with_defaults checked the template");
        let mut values = BTreeMap::new();
        for (index, piece) in parts.iter().enumerate() {
            let Piece::Variable(name) = piece else {
                continue;
            };
            let first = index == 1 && self.url.starts_with('{');
            let plain =
                if first && matches!(parts[index + 1], Piece::Literal(s) if s.starts_with("://")) {
                    "https"
                } else if first && base.is_none() {
                    "https://a"
                } else if matches!(parts[index - 1], Piece::Literal(s) if s.ends_with(':')) {
                    "1"
                } else {
                    "a"
                };
            let chosen = values.entry(*name).or_insert(plain);
            // A digit also works for a name reused in a host or path.
            if *chosen == "a" && plain == "1" {
                *chosen = plain;
            }
        }
        let sendable = |values: &BTreeMap<&str, &str>| {
            let chosen = |name: &str| {
                values
                    .get(name)
                    .copied()
                    .filter(|v| !v.contains(['{', '}']))
            };
            join(&parts, chosen, target_bytes)
                .ok()
                .filter(|url| {
                    uri::server_expansion_defect(&self.url, url, |name| {
                        values.get(name).map(|v| v.len())
                    })
                    .is_none()
                })
                .and_then(|url| destination(&url, base))
                .is_some()
        };
        let mut valid = sendable(&values);
        let enums: Vec<_> = values
            .keys()
            .copied()
            .filter_map(|name| {
                let variable = &self.variables[name];
                Some((name, variable.allowed.as_ref()?, variable.default.as_str()))
            })
            .collect();
        if enums.is_empty() {
            return Ok(valid);
        }
        // First preserve every enum default: a plain value for an unrestricted
        // variable may already fix the URL.
        let mut defaults = values.clone();
        defaults.extend(enums.iter().map(|&(name, _, default)| (name, default)));
        if sendable(&defaults) {
            return Ok(true);
        }
        for (name, allowed, _) in enums {
            if valid && allowed.contains_key(values[name]) {
                continue;
            }
            valid = false;
            for candidate in allowed.keys() {
                check(control)?;
                if candidate.len() <= target_bytes && !candidate.contains(['{', '}']) {
                    values.insert(name, candidate);
                    if sendable(&values) {
                        valid = true;
                        break;
                    }
                }
            }
            if !valid {
                return Ok(false);
            }
        }
        Ok(valid)
    }
    /// Whether the live-input rule lets the first request go to `destination`. A server
    /// declared in a resource obtained by reference is live input, as a retrieved document
    /// is: it may be the destination only when that is the origin of the source's
    /// `location` as written, or when context names it, by a `server.url` whose template
    /// fixes an absolute origin by literal text and variables context supplies. A server
    /// in an embedded entry document applies as written.
    pub fn admits_live(
        &self,
        choice: &Choice<'_>,
        destination: &Destination,
        location: Option<&str>,
        retrieved_entry: bool,
    ) -> bool {
        if (!self.live && !retrieved_entry) || location == Some(destination.canonical.as_str()) {
            return true;
        }
        choice.url.as_deref() == Some(self.url.as_str())
            && self.authority_variables().is_some_and(|names| {
                names.iter().all(|name| {
                    choice
                        .variables
                        .and_then(|v| v.get(name))
                        .is_some_and(|v| v.as_str().is_some())
                })
            })
    }
    /// Whether a call may go to this server because `server.url` names it, when the kind
    /// declares no variables, as Swagger 2.0 ([`Self::admits_live`]).
    pub fn nameable(
        &self,
        location: Option<&str>,
        retrieved_entry: bool,
        target_bytes: usize,
    ) -> bool {
        let choice = Choice {
            url: Some(Cow::Borrowed(&self.url)),
            variables: None,
        };
        self.usable
            && (self.target(&choice, target_bytes))
                .is_ok_and(|to| self.admits_live(&choice, &to, location, retrieved_entry))
    }
    /// The variables in the scheme and authority of an absolute URL template, `None` when
    /// the template does not begin with a literal scheme, or a retrieval URI gives the
    /// scheme or host, so its origin would come from a base rather than the caller.
    pub fn authority_variables(&self) -> Option<Vec<&str>> {
        if self.retrieved {
            return None;
        }
        let (scheme, rest) = self.url.split_once("://")?;
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        {
            return None;
        }
        let authority = rest.split('/').next().unwrap_or(rest);
        Some(
            pieces(authority)?
                .into_iter()
                .filter_map(|piece| match piece {
                    Piece::Variable(name) => Some(name),
                    Piece::Literal(_) => None,
                })
                .collect(),
        )
    }
    /// Why a choice's `variables` cannot apply to this server, as a refusal says it, `None`
    /// when every declaration of its URL declares each of them with a value its `enum` allows
    /// (OA31-089): for the first variable context gives, in its order, that a declaration
    /// lacks, the variables the URL declares; for one whose value is not a string, its name;
    /// and for one whose value an `enum` excludes, its name and the values that `enum`
    /// allows. A name the URL does not declare comes from context alone and is never
    /// repeated, nor is any value context gives.
    fn unadmitted(&self, variables: Option<JsonRef<'_>>) -> Option<Message> {
        let url = self.quoted_url();
        for member in variables
            .into_iter()
            .flat_map(|v| v.members().into_iter().flatten())
        {
            let name = member.name.as_str().unwrap_or_default();
            let Some(variable) = self.variables.get(&*name) else {
                return Some(message!(
                    "Context gives a server variable the server {} does not declare (OA31-089). It declares {}.",
                    url,
                    if self.variables.is_empty() {
                        "none".into()
                    } else {
                        Message::list(self.variables.keys())
                    }
                ));
            };
            let Some(value) = member.value.as_str() else {
                return Some(message!(
                    "Context gives the variable {:?} of the server {} a value that is not a string (OA31-089).",
                    name,
                    url
                ));
            };
            if let Some(allowed) = &variable.allowed
                && !allowed.contains_key(&*value)
            {
                return Some(message!(
                    "Context gives the variable {:?} of the server {} a value outside its enum (OA31-089). It allows {}.",
                    name,
                    url,
                    Message::list(allowed.keys())
                ));
            }
        }
        None
    }
}

/// One list's servers, shared by the operations whose effective list it is, or why none
/// of them can be used. Ok(None) means a Swagger operation needs a
/// caller-supplied base because its description has no retrieval origin.
pub(crate) type Analyzed = Result<Option<Arc<[Server]>>, crate::analysis::ProfileFailure>;
/// The effective server lists of one prepared source, each analyzed once and shared by
/// every operation whose effective list it is.
pub(crate) struct Lists {
    /// The client's request-target budget, which no template expansion exceeds.
    target_bytes: usize,
    /// Whether the source is read under the 3.0 kind, whose `enum` limits only supplied
    /// values (OA30-021).
    openapi30: bool,
    /// Whether the host accepts a caller's base URL (`Options::caller_base_url`), which can
    /// stand for a list of servers the kinds exclude.
    caller_base_url: bool,
    /// Each analyzed list by the [`identity`] of the value that identifies it.
    analyzed: BTreeMap<(usize, usize), Analyzed>,
    /// The entry document's own `servers` member, looked up once.
    document_servers: Option<Option<Value>>,
    /// Server declarations examined, the unit server analysis is linear in.
    #[cfg(test)]
    pub examined: usize,
}
impl Lists {
    /// No list analyzed yet, under the client's request-target budget, for a source read
    /// under the 3.0 kind when `openapi30`, by a host accepting a caller's base URL when
    /// `caller_base_url`.
    pub fn new(target_bytes: usize, openapi30: bool, caller_base_url: bool) -> Self {
        Self {
            target_bytes,
            openapi30,
            caller_base_url,
            analyzed: BTreeMap::new(),
            document_servers: None,
            #[cfg(test)]
            examined: 0,
        }
    }
    /// Swagger declares scheme choices separately from host and basePath.
    /// Use the client's effective declarations, then apply the common host controls.
    pub fn swagger(
        &mut self,
        document: &Document,
        operation: &Operation,
        budget: &mut usize,
        control: &dyn WorkControl,
        cancellation: &dynamic_openapi_client::Cancellation,
    ) -> Result<Analyzed, Error> {
        let root = document.root();
        let declaring = operation.value().get("schemes").unwrap_or(root.clone());
        let key = identity(&declaring);
        if let Some(cached) = self.analyzed.get(&key) {
            return Ok(cached.clone());
        }
        let list = operation.servers_with_cancellation(cancellation);
        check(control)?;
        let list = match list {
            Ok(list) => list,
            // No effective destination exists: the description and its location leave the scheme
            // or host out, `schemes` is empty, or the location's scheme is not http or https
            // (OA20-034). Never synthesize one.
            Err(issue) if matches!(issue.code(), Code::MissingBase | Code::InvalidDestination) => {
                self.analyzed.insert(key, Ok(None));
                return Ok(Ok(None));
            }
            Err(issue) => {
                if let Some(error) = crate::analysis::stopped(&issue, "description-limit") {
                    return Err(error);
                }
                let known =
                    unusable_base_path(&root, &issue).or_else(|| unusable_host(&root, &issue));
                let failure: Analyzed = Err(match known {
                    Some(failure) => {
                        charge(budget, failure.message.as_ref().map_or(0, |m| m.len()))?;
                        failure
                    }
                    None => "server-profile-unimplemented".into(),
                });
                self.analyzed.insert(key, failure.clone());
                return Ok(failure);
            }
        };
        let schemes = operation.value().get("schemes");
        let retrieved =
            root.get("host").is_none() || schemes.or_else(|| root.get("schemes")).is_none();
        let mut declarations = Vec::new();
        for server in list {
            check(control)?;
            if server.url.contains(['{', '}', '\\']) {
                let failure: Analyzed = Err("server-profile-unimplemented".into());
                self.analyzed.insert(key, failure.clone());
                return Ok(failure);
            }
            declarations.push(Declaration {
                url: server.url,
                url_pointer: "/host".to_owned(),
                variables: None,
                description: None,
                retrieved,
            });
        }
        // `schemes` in a resource obtained by reference are live input (OA20-035).
        let result = self.analyze(document, &declaring, &declarations, budget, control)?;
        self.analyzed.insert(key, result.clone());
        Ok(result)
    }
    /// The effective servers in election order, one entry per distinct URL. Two
    /// declarations of one URL with different variables cannot be told apart by a choice,
    /// so that URL is unusable. `Ok(Err(_))` means none of them can be used; `Err` stops
    /// the whole source's analysis, for its budget or for cancellation. `path_item` is
    /// the operation's resolved Path Item chain, when the analysis established it.
    ///
    /// The effective list is found first, and its servers are read only when that list has
    /// not been analyzed yet, so each distinct list is read once however many operations
    /// inherit it.
    pub fn effective(
        &mut self,
        document: &Document,
        operation: &Operation,
        path_item: Option<&[Value]>,
        budget: &mut usize,
        control: &dyn WorkControl,
    ) -> Result<Analyzed, Error> {
        // A declared list is identified by its value; the implied `/` by the entry
        // document. That value's document is also the one a relative URL resolves against.
        let (declaring, list) = match self.declaring(document, operation, path_item) {
            Some(list) => (list.clone(), Some(list)),
            None => (document.root(), None),
        };
        let key = identity(&declaring);
        if let Some(analyzed) = self.analyzed.get(&key) {
            return Ok(analyzed.clone());
        }
        let declarations = match list {
            None => Ok(vec![Declaration {
                url: "/".to_owned(),
                url_pointer: "/servers".to_owned(),
                variables: None,
                description: None,
                retrieved: false,
            }]),
            Some(list) => declared(&list),
        };
        let analyzed = match declarations {
            Ok(declarations) => {
                self.analyze(document, &declaring, &declarations, budget, control)?
            }
            Err(failure) => Err(failure),
        };
        self.analyzed.insert(key, analyzed.clone());
        Ok(analyzed)
    }
    /// The effective list: the operation's own `servers`, else the first in its Path Item
    /// chain, else the entry document's, each level that is absent or empty deferring to the
    /// next. `None` when no level declares a server, which implies one at `/`. Without a
    /// resolved chain, the list the client's inspection of the operation elects stands for
    /// the Path Item's level.
    fn declaring(
        &mut self,
        document: &Document,
        operation: &Operation,
        path_item: Option<&[Value]>,
    ) -> Option<Value> {
        let own = operation.value().get("servers");
        let item = match path_item {
            Some(chain) => chain.iter().find_map(|item| item.get("servers")),
            None => operation.inspect().servers,
        };
        let root = self
            .document_servers
            .get_or_insert_with(|| document.root().get("servers"))
            .clone();
        [own, item, root]
            .into_iter()
            .flatten()
            .find(|list| list.elements().is_none_or(|mut e| e.next().is_some()))
    }
    fn analyze(
        &mut self,
        document: &Document,
        declaring: &Value,
        declarations: &[Declaration],
        budget: &mut usize,
        control: &dyn WorkControl,
    ) -> Result<Analyzed, Error> {
        // The first declaration of each URL, with the later ones whose variables are not the
        // same JSON value. The others are dropped from the list. The first one's variables
        // are parsed once, when a later declaration writes them differently.
        let mut first = BTreeMap::new();
        let mut distinct: Vec<(&Declaration, bool, _)> = Vec::new();
        for declaration in declarations {
            check(control)?;
            #[cfg(test)]
            {
                self.examined += 1;
            }
            let at = *first
                .entry(declaration.url.as_str())
                .or_insert(distinct.len());
            if at == distinct.len() {
                distinct.push((declaration, false, None));
                continue;
            }
            let (earlier, differing, parsed) = &mut distinct[at];
            if !*differing
                && !same_variables(
                    earlier.variables.as_ref(),
                    declaration.variables.as_ref(),
                    parsed,
                )
            {
                *differing = true;
            }
        }
        // A list declared outside the entry document came from a resource obtained by
        // reference, whose servers are live input.
        let live = declaring.source_context().id != document.root().source_context().id;
        // Only a relative URL or a template needs the base, looked up once for the list.
        let mut base: Option<Option<Arc<str>>> = None;
        let mut lookup = || {
            base.get_or_insert_with(|| retrieval(document, declaring).map(Arc::from))
                .clone()
        };
        let mut servers = Vec::new();
        for (declaration, differing, _) in distinct {
            check(control)?;
            let mut server = declare(
                declaration.url.clone(),
                declaration.variables.as_ref(),
                &mut lookup,
                self.target_bytes,
                self.openapi30,
                control,
            )?;
            if document.edition() == Ok(dynamic_openapi_client::inspect::Edition::OpenApi32)
                && server.url.contains(['{', '}'])
            {
                let mut used = BTreeSet::new();
                const MALFORMED: &str = "its URL template is malformed (OA32-025)";
                let defect = match pieces(&server.url) {
                    None => Some(MALFORMED),
                    Some(parts) => parts.into_iter().find_map(|part| match part {
                        Piece::Variable(name)
                            if name.is_empty() || name.contains(['{', '}', '/', '?', '#']) =>
                        {
                            Some(MALFORMED)
                        }
                        Piece::Variable(name) if !used.insert(name) => {
                            Some("its URL template repeats a variable (OA32-025)")
                        }
                        _ => None,
                    }),
                };
                if let Some(defect) = defect {
                    server.usable = false;
                    server.needs_base = true;
                    server.target = None;
                    server.unusable = defect;
                    server.defect_rule = Some("OA32-025");
                }
            }
            server.description = declaration.description.clone();
            server.retrieved = declaration.retrieved;
            server.swagger =
                document.edition() == Ok(dynamic_openapi_client::inspect::Edition::Swagger20);
            if server.defect_rule.is_some() && server.defect_pointer.is_none() {
                server.defect_pointer = Some(match &server.defect_variable {
                    Some(name) => {
                        let parent = declaration
                            .url_pointer
                            .strip_suffix("/url")
                            .expect("URL pointer");
                        let name_token = crate::request::pointer_token(name);
                        let default = if server.variables.contains_key(name) {
                            "/default"
                        } else {
                            ""
                        };
                        format!("{parent}/variables/{name_token}{default}")
                    }
                    None => declaration.url_pointer.clone(),
                });
            }
            if differing {
                server.ambiguous = true;
                server.needs_base = true;
                server.usable = false;
            }
            server.live = live;
            charge(budget, server.retained_bytes())?;
            servers.push(server);
        }
        if let Some(Some(base)) = &base {
            charge(budget, base.len())?;
        }
        // The kinds exclude a server of another protocol than `http` or `https` (OA31-093,
        // OA31-132), but a caller's base URL replaces the effective servers (OA31-088). So a
        // target whose every effective server is excluded is still called at a base URL of
        // the caller's own, and is excluded under OA31-093 only when the host refuses one.
        // Without one a call refuses ([`choose`]): no case of OA31-130 asks for it.
        let excluded = !servers.is_empty() && servers.iter().all(|s| s.excluded && !s.ambiguous);
        Ok(
            if servers.iter().any(|s| s.usable || s.needs_base)
                || (excluded && self.caller_base_url)
            {
                Ok(Some(Arc::from(servers)))
            } else if excluded {
                let at = declaring.location().pointer.clone();
                Err(crate::analysis::ProfileFailure {
                    remedy: Some(Box::new(crate::Remedy::description(at))),
                    .."server-scheme-excluded".into()
                })
            } else {
                let rule = servers
                    .iter()
                    .filter(|server| !server.excluded)
                    .find_map(|server| server.defect_rule)
                    .filter(|_| {
                        servers
                            .iter()
                            .all(|s| s.excluded || s.defect_rule.is_some())
                    });
                let message = Message::join(servers.iter().map(Server::failure_message), " ");
                charge(budget, message.len())?;
                Err(crate::analysis::ProfileFailure {
                    // Several effective declarations can fail for different causes.
                    class: servers
                        .first()
                        .map(|first| first.refusal_class)
                        .filter(|class| servers.iter().all(|s| s.refusal_class == *class))
                        .or(rule.map(|_| crate::RefusalClass::Unusable)),
                    code: if rule.is_some() {
                        URL_UNUSABLE
                    } else {
                        "server-profile-unimplemented"
                    },
                    message: Some(Arc::new(message)),
                    rule,
                    remedy: servers.iter().find_map(Server::defect_remedy).map(Box::new),
                    complete: false,
                })
            },
        )
    }
}
pub(crate) const URL_UNUSABLE: &str = "server-url-unusable";
pub(crate) const BASE_PATH_UNUSABLE: &str = "base-path-unusable";

/// The failure of every operation of a Swagger document whose `basePath` is the declaration
/// the client refused, with what is wrong with it. One sentence serves them all, so a
/// reader can report the shared cause once.
fn unusable_base_path(
    root: &Value,
    issue: &crate::Diagnostic,
) -> Option<crate::analysis::ProfileFailure> {
    const POINTER: &str = "/basePath";
    if issue.location()?.pointer != POINTER {
        return None;
    }
    let declared = root.get("basePath")?;
    let cause = match declared.as_str() {
        None => "The description's basePath must be text.".into(),
        Some(path) => {
            let shown = crate::needs::display_uri(path);
            if path.contains(['{', '}']) {
                message!(
                    "The description's basePath {:?} holds a brace, and Swagger 2.0 allows no template there. If this file is a template, use the finished description made from it.",
                    shown
                )
            } else if let Some(c) = path.chars().find(|c| matches!(c, '?' | '#' | '\\')) {
                message!(
                    "The description's basePath {:?} holds {:?}, which a path cannot contain.",
                    shown,
                    c.to_string()
                )
            } else {
                message!(
                    "The description's basePath {:?} does not start with \"/\".",
                    shown
                )
            }
        }
    };
    Some(crate::analysis::ProfileFailure {
        message: Some(Arc::new(cause.fixed(
            " No operation has a usable address until it is a plain path such as \"/api/v1\".",
        ))),
        complete: true,
        remedy: Some(Box::new(Remedy::description(POINTER))),
        ..BASE_PATH_UNUSABLE.into()
    })
}
/// The failure of every operation of a Swagger document whose `host` is no host with an
/// optional port (OA20-033). A caller's base URL still replaces the servers (OA31-088).
fn unusable_host(
    root: &Value,
    issue: &crate::Diagnostic,
) -> Option<crate::analysis::ProfileFailure> {
    const POINTER: &str = "/host";
    if issue.location()?.pointer != POINTER {
        return None;
    }
    let cause = match root.get("host")?.as_str() {
        None => "The description's host must be text.".into(),
        Some(host) => message!(
            "The description's host {:?} is not a host with an optional port (OA20-033).",
            crate::needs::display_uri(host)
        ),
    };
    Some(crate::analysis::ProfileFailure {
        message: Some(Arc::new(cause.fixed(
            " No operation has a usable address until it is one such as \"api.example\" or \"api.example:8443\".",
        ))),
        complete: true,
        rule: Some("OA20-033"),
        remedy: Some(Box::new(Remedy::description(POINTER))),
        ..URL_UNUSABLE.into()
    })
}
const SCHEME_EXCLUDED: &str = "its scheme is neither http nor https (OA31-093)";
/// One Server Object of an effective list: its URL as written, its `variables` and its
/// `description`.
struct Declaration {
    url: String,
    url_pointer: String,
    variables: Option<Value>,
    description: Option<String>,
    /// Whether a retrieval URI gives the scheme or host of `url`.
    retrieved: bool,
}
/// The Server Objects of a list: each needs a string `url`.
fn declared(list: &Value) -> Result<Vec<Declaration>, crate::analysis::ProfileFailure> {
    let malformed = |at: &Value, why: &'static str| crate::analysis::ProfileFailure {
        class: Some(crate::RefusalClass::Unusable),
        message: Some(Arc::new(message!(
            "The servers declaration at {:?} {} (OA31-023).",
            at.location().pointer,
            Message::from(why)
        ))),
        complete: true,
        remedy: Some(Box::new(Remedy::description(at.location().pointer))),
        .."operation-description-unavailable".into()
    };
    list.elements()
        .ok_or_else(|| malformed(list, "is not an array"))?
        .map(|server| {
            Ok(Declaration {
                url: server
                    .get("url")
                    .and_then(|url| url.as_str().map(str::to_owned))
                    .ok_or_else(|| {
                        malformed(&server, "is not a Server Object with a string url")
                    })?,
                url_pointer: format!("{}/url", server.location().pointer),
                variables: server.get("variables"),
                description: server
                    .get("description")
                    .and_then(|said| said.as_str().map(str::to_owned)),
                retrieved: false,
            })
        })
        .collect()
}
/// Whether two declarations of one URL declare the same `variables`: the same JSON value,
/// whatever its member order, spacing or escapes. Equal text needs no parse; otherwise
/// both are compared as exact JSON, `earlier` parsed once into `cache` for every later
/// declaration of its URL. A value that cannot be compared is not the same.
fn same_variables(
    earlier: Option<&Value>,
    later: Option<&Value>,
    cache: &mut Option<Option<JsonValue>>,
) -> bool {
    match (earlier, later) {
        (None, None) => true,
        (None, Some(map)) | (Some(map), None) => map.members().is_some_and(|m| m.len() == 0),
        (Some(earlier), Some(later)) if earlier.raw() == later.raw() => true,
        (Some(earlier), Some(later)) => {
            let earlier = cache.get_or_insert_with(|| JsonValue::parse(earlier.raw()).ok());
            let later = JsonValue::parse(later.raw()).ok();
            matches!((earlier, later), (Some(a), Some(b)) if a.semantic_eq(&b) == Some(true))
        }
    }
}
/// A value's identity among the prepared source's documents: the source text holding it
/// and the byte offset where the value starts there. It costs the same for any value.
fn identity(value: &Value) -> (usize, usize) {
    let offset = value.raw().as_ptr().addr() - value.source().as_ptr().addr();
    (value.source_context().id, offset)
}
fn retrieval(document: &Document, value: &Value) -> Option<String> {
    let id = value.source_context().id;
    document
        .resources()
        .find(|resource| resource.root().source_context().id == id)
        .and_then(|resource| resource.retrieval_uri().map(str::to_owned))
}
fn declare(
    url: String,
    variables: Option<&Value>,
    base: &mut impl FnMut() -> Option<Arc<str>>,
    target_bytes: usize,
    openapi30: bool,
    control: &dyn WorkControl,
) -> Result<Server, Error> {
    let mut server = Server {
        url,
        description: None,
        variables: BTreeMap::new(),
        base: None,
        target: None,
        usable: false,
        unusable: "",
        refusal_class: crate::RefusalClass::Unusable,
        defect_rule: None,
        defect_pointer: None,
        defect_variable: None,
        needs_base: false,
        excluded: false,
        live: false,
        ambiguous: false,
        swagger: false,
        retrieved: false,
    };
    server.excluded = absolute(&server.url)
        && server.url.split_once(':').is_some_and(|(scheme, _)| {
            !["http", "https"]
                .iter()
                .any(|s| scheme.eq_ignore_ascii_case(s))
        });
    let mut declared = match declared_variables(variables, openapi30, control)? {
        Ok(declared) => declared,
        Err((rule, cause, pointer)) => {
            server.defect_pointer = Some(pointer);
            server.defect_rule = Some(rule);
            server.unusable = cause;
            return Ok(server);
        }
    };
    let resolved = with_defaults(&server.url, &mut declared, target_bytes);
    server.variables = declared;
    let (resolved, templated) = match resolved? {
        Ok(result) => result,
        Err((rule, reason, class, missing)) => {
            server.defect_variable = missing.map(str::to_owned);
            server.refusal_class = class;
            server.unusable = reason;
            server.defect_rule = Some(rule);
            return Ok(server);
        }
    };
    // A relative URL needs its base, and so does a template: a supplied value can make the
    // chosen URL relative even when the default is absolute, and the client resolves it
    // against the declaring document's location.
    let relative = !absolute(&resolved);
    let base = if relative || templated { base() } else { None };
    // A URL without variables is checked once here; a template, once its values are known.
    let defect = uri::server_expansion_defect(&server.url, &resolved, |name| {
        server.variables.get(name).map(|v| v.default.len())
    });
    let safe = defect.is_none();
    let absolute = safe
        .then(|| self::resolved(&resolved, base.as_deref()))
        .flatten();
    let target = absolute
        .as_deref()
        .and_then(normalized)
        .and_then(Destination::of);
    if target.is_none() {
        // A relative URL with no base, or one resolving to another scheme, needs a base URL.
        server.needs_base = safe
            && relative
            && fluent_uri::UriRef::parse(resolved.as_ref())
                .is_ok_and(|u| u.query().is_none() && u.fragment().is_none())
            && absolute.as_deref().is_none_or(|url| {
                url::Url::parse(url).is_ok_and(|u| !matches!(u.scheme(), "http" | "https"))
            });
        let has_query = resolved.contains(['?', '#']);
        let fixed_dot_segment = absolute
            .as_deref()
            .and_then(|url| fluent_uri::UriRef::parse(url).ok())
            .is_some_and(|u| u.path().as_str().split('/').any(uri::dot_segment));
        if templated
            && !server.excluded
            && !has_query
            && !fixed_dot_segment
            && !server.needs_base
            && server.has_sendable_substitution(base.as_deref(), target_bytes, control)?
        {
            server.usable = true;
            server.base = base;
            return Ok(server);
        }
        (server.refusal_class, server.unusable, server.defect_rule) = if server.excluded {
            (crate::RefusalClass::Excluded, SCHEME_EXCLUDED, None)
        } else if has_query {
            (
                crate::RefusalClass::Unusable,
                if resolved.contains('?') {
                    "its URL with its defaults holds a query (OA31-090)"
                } else {
                    "its URL with its defaults holds a fragment (OA31-090)"
                },
                Some("OA31-090"),
            )
        } else if absolute
            .as_ref()
            .is_some_and(|url| matches!(url::Url::parse(url), Err(url::ParseError::InvalidPort)))
        {
            (
                crate::RefusalClass::CannotBeSent,
                "its URL with its defaults has an invalid port (OA31-091, OA31-093)",
                Some("OA31-093"),
            )
        } else if let Some((name, defect)) = defect {
            server.defect_variable = Some(name.to_owned());
            (
                crate::RefusalClass::CannotBeSent,
                expansion_cause(defect),
                Some(if defect == uri::ServerExpansionDefect::PathSpace {
                    "OA31-091"
                } else {
                    "OA31-089"
                }),
            )
        } else if fixed_dot_segment {
            (
                crate::RefusalClass::CannotBeSent,
                "its URL path has a fixed dot segment that the URL parser removes (OA31-091)",
                Some("OA31-091"),
            )
        } else {
            (
                crate::RefusalClass::CannotBeSent,
                "its URL with its defaults makes no http or https URL without userinfo, query or fragment that parsing leaves unchanged (OA31-091, OA31-093)",
                (!server.needs_base && (!templated || has_unsendable_literal(&server.url)))
                    .then_some("OA31-091"),
            )
        };
        return Ok(server);
    }
    server.base = base;
    server.usable = true;
    if !templated {
        server.target = target;
    }
    Ok(server)
}

fn expansion_cause(defect: uri::ServerExpansionDefect) -> &'static str {
    match defect {
        uri::ServerExpansionDefect::DotSegment => "a URL with a dot segment (OA31-089)",
        uri::ServerExpansionDefect::LeadingSlash => "a URL with a second leading slash (OA31-089)",
        uri::ServerExpansionDefect::PathSpace => {
            "a path where the URL parser would encode a space (OA31-091, OA31-093)"
        }
    }
}

fn has_unsendable_literal(url: &str) -> bool {
    let Some(parts) = pieces(url) else {
        return false;
    };
    parts
        .iter()
        .any(|piece| matches!(piece, Piece::Literal(text) if text.contains([' ', '\\', '?', '#'])))
        || url.split_once("://").is_some_and(|(scheme, rest)| {
            ["http", "https"]
                .iter()
                .any(|s| scheme.eq_ignore_ascii_case(s))
                && rest
                    .split(['/', '{', '?', '#'])
                    .next()
                    .is_some_and(|prefix| prefix.contains('@'))
        })
}
type DefaultUrl<'a> = Result<
    (Cow<'a, str>, bool),
    (
        &'static str,
        &'static str,
        crate::RefusalClass,
        Option<&'a str>,
    ),
>;

/// The URL with every variable at its default, and whether it has variables. Each
/// variable the template uses is marked used. A bad template or default gives the
/// reason the URL is unusable. An expansion longer than `target_bytes` exhausts the
/// budget before the URL is built.
fn with_defaults<'u>(
    url: &'u str,
    declared: &mut BTreeMap<String, Variable>,
    target_bytes: usize,
) -> Result<DefaultUrl<'u>, Error> {
    const INVALID_TEMPLATE: &str = "its URL is not a well-formed template (OA31-023)";
    if !url.contains(['{', '}']) {
        return Ok(Ok((Cow::Borrowed(url), false)));
    }
    let Some(pieces) = pieces(url) else {
        return Ok(Err((
            "OA31-023",
            INVALID_TEMPLATE,
            crate::RefusalClass::Unusable,
            None,
        )));
    };
    for piece in &pieces {
        if let Piece::Variable(name) = piece {
            let Some(variable) = declared.get_mut(*name) else {
                return Ok(Err((
                    "OA31-089",
                    "its URL has an expression with no declared variable (OA31-089)",
                    crate::RefusalClass::CannotBeSent,
                    Some(*name),
                )));
            };
            variable.used = true;
        }
    }
    let declared = &*declared;
    match join(
        &pieces,
        |name| declared.get(name).map(|v| v.default.as_str()),
        target_bytes,
    ) {
        Ok(url) => Ok(Ok((Cow::Owned(url), true))),
        Err(Unjoined::Unusable) => unreachable!("every variable has a declared default"),
        Err(Unjoined::TooLong) => Err(Error::new(
            ErrorKind::Limit,
            "target-limit",
            crate::Remedy::implementation_limit("limits.target_bytes"),
        )),
    }
}
/// Each declared variable needs a string `default`; a declared `enum` must be a list of
/// strings. Under the 3.1 kind it must also be nonempty and contain the default (OA31-089).
/// Under the 3.0 kind (`openapi30`) it limits only supplied values, so an empty `enum`, or
/// a default outside it, is no defect, and a supplied value equal to the default is allowed
/// beside the listed ones (OA30-021).
type VariableDefect = (&'static str, &'static str, String);
type Variables = BTreeMap<String, Variable>;
const ENUM_WITHOUT_DEFAULT: &str =
    "it has a variable enum that does not contain its default (OA31-089)";

fn declared_variables(
    variables: Option<&Value>,
    openapi30: bool,
    control: &dyn WorkControl,
) -> Result<Result<Variables, VariableDefect>, Error> {
    let Some(variables) = variables else {
        return Ok(Ok(BTreeMap::new()));
    };
    let Some(members) = variables.members() else {
        return Ok(Err((
            "OA31-023",
            "its variables member must be an object (OA31-023)",
            variables.location().pointer,
        )));
    };
    let mut declared = BTreeMap::new();
    for (name, declaration) in members {
        check(control)?;
        let variable = match variable(&declaration, openapi30) {
            Ok(variable) => variable,
            Err(defect) => return Ok(Err(defect)),
        };
        // The document repeats no member name, so each variable is declared once.
        declared.entry(name.to_owned()).or_insert(variable);
    }
    Ok(Ok(declared))
}
fn variable(declaration: &Value, openapi30: bool) -> Result<Variable, VariableDefect> {
    let default = declaration
        .get("default")
        .as_ref()
        .and_then(Value::as_str)
        .ok_or_else(|| {
            (
                "OA31-023",
                "a server variable requires a string default (OA31-023)",
                format!("{}/default", declaration.location().pointer),
            )
        })?
        .to_owned();
    let allowed = match declaration.get("enum") {
        None => None,
        Some(list) => {
            // Each value at its first position; a repeat adds nothing.
            let mut values = BTreeMap::new();
            for (position, value) in list
                .elements()
                .ok_or_else(|| {
                    (
                        "OA31-023",
                        "a server variable enum must be an array (OA31-023)",
                        list.location().pointer,
                    )
                })?
                .enumerate()
            {
                let name = value.as_str().ok_or_else(|| {
                    (
                        "OA31-023",
                        "a server variable enum contains an item that must be a string (OA31-023)",
                        value.location().pointer,
                    )
                })?;
                values.entry(name.to_owned()).or_insert(position);
            }
            if openapi30 {
                let after = values.len();
                values.entry(default.clone()).or_insert(after);
            } else if !values.contains_key(&default) {
                return Err(("OA31-089", ENUM_WITHOUT_DEFAULT, list.location().pointer));
            }
            Some(values)
        }
    };
    Ok(Variable {
        default,
        allowed,
        used: false,
    })
}
/// The values an `enum` allows, in document order.
fn listed(allowed: &BTreeMap<String, usize>) -> Vec<&str> {
    let mut values: Vec<(&str, usize)> = allowed
        .iter()
        .map(|(value, position)| (value.as_str(), *position))
        .collect();
    values.sort_by_key(|(_, position)| *position);
    values.into_iter().map(|(value, _)| value).collect()
}
enum Piece<'a> {
    Literal(&'a str),
    Variable(&'a str),
}
/// Why a template has no substitution.
enum Unjoined {
    /// A variable has no value to substitute.
    Unusable,
    /// The substitution would be longer than the request-target budget.
    TooLong,
}
/// Split a URL template as the client reads it: each `{` opens a variable name that the
/// next `}` closes, and no `}` may stand outside one.
fn pieces(template: &str) -> Option<Vec<Piece<'_>>> {
    let mut pieces = vec![];
    let mut rest = template;
    while let Some(begin) = rest.find('{') {
        let end = rest[begin + 1..].find('}')? + begin + 1;
        pieces.push(Piece::Literal(&rest[..begin]));
        pieces.push(Piece::Variable(&rest[begin + 1..end]));
        rest = &rest[end + 1..];
    }
    pieces.push(Piece::Literal(rest));
    pieces
        .iter()
        .all(|p| !matches!(p, Piece::Literal(text) if text.contains('}')))
        .then_some(pieces)
}
/// Substitute each variable with the value the caller admits. The URL is
/// never longer than `target_bytes`: each piece is checked before it is copied, so a
/// value repeated many times cannot build more. The client refuses a longer target too.
fn join<V: AsRef<str>>(
    pieces: &[Piece<'_>],
    value: impl Fn(&str) -> Option<V>,
    target_bytes: usize,
) -> Result<String, Unjoined> {
    let mut out = String::new();
    for piece in pieces {
        let supplied;
        let text: &str = match piece {
            Piece::Literal(text) => text,
            Piece::Variable(name) => {
                supplied = value(name).ok_or(Unjoined::Unusable)?;
                supplied.as_ref()
            }
        };
        if out
            .len()
            .checked_add(text.len())
            .is_none_or(|n| n > target_bytes)
        {
            return Err(Unjoined::TooLong);
        }
        out.push_str(text);
    }
    Ok(out)
}
fn substitute<V: AsRef<str>>(
    template: &str,
    value: impl Fn(&str) -> Option<V>,
    target_bytes: usize,
) -> Option<String> {
    join(
        &pieces(template)?,
        |name| value(name).filter(|v| !v.as_ref().contains(['{', '}'])),
        target_bytes,
    )
    .ok()
}
fn destination(url: &str, base: Option<&str>) -> Option<Destination> {
    Destination::of(normalized(&resolved(url, base)?)?)
}

/// A resolved server URL as the URL Standard's parser reads it and its serializer writes it,
/// which is what the target URL starts with: lowercase scheme and host, IDNA A-labels, IPv4
/// and IPv6 addresses in their one spelling, and no port when it is the scheme's default.
/// Only those may change. `None` when the parser rejects the URL, when it is not `http` or
/// `https`, holds userinfo, a query, a fragment or a backslash, or when the parser would
/// change its path: a change to the target's path cannot be sent.
pub(crate) fn normalized(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || url.contains('\\')
    {
        return None;
    }
    // The path as written: what follows the authority, `/` when that is empty.
    let (_, rest) = url.split_once("://")?;
    let path = rest.find('/').map_or("/", |at| &rest[at..]);
    (parsed.path() == path).then(|| parsed.into())
}
/// A server URL as an absolute URL, resolving a relative URL against its base. A relative
/// URL with a query or fragment has none; an absolute URL is left to [`normalized`], whose
/// parser also reads a host written as a U-label.
fn resolved(url: &str, base: Option<&str>) -> Option<String> {
    if absolute(url) {
        return Some(url.to_owned());
    }
    let parsed = fluent_uri::UriRef::parse(url).ok()?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    uri::resolve(url, base?).ok()
}
/// Whether a URL begins with a scheme (RFC 3986 section 3.1).
fn absolute(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        scheme
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    })
}

/// The caller's `server`, checked against the chosen declaration.
pub(crate) struct Choice<'a> {
    url: Option<Cow<'a, str>>,
    variables: Option<JsonRef<'a>>,
}
impl<'a> Choice<'a> {
    /// The value supplied for the variable `name`, if any.
    pub fn supplied(&self, name: &str) -> Option<Cow<'a, str>> {
        self.variables
            .and_then(|v| v.get(name))
            .and_then(JsonRef::as_str)
    }
    /// The supplied variables the server's URL substitutes, each name and its value as JSON
    /// text, which a challenge requires again unchanged. A supplied value for a variable the
    /// URL does not use changes nothing and is left out, so a challenge never repeats it.
    pub fn kept(&self, server: &Server) -> Vec<(&'a str, String)> {
        self.used(server)
            .map(|(name, value)| (name, value.text().into_owned()))
            .collect()
    }

    /// Supplied variables substituted by the elected declaration.
    pub fn used<'s>(
        &'s self,
        server: &'s Server,
    ) -> impl Iterator<Item = (&'a str, JsonRef<'a>)> + 's {
        self.variables
            .into_iter()
            .flat_map(|v| v.members().into_iter().flatten())
            .filter_map(|m| {
                let name = borrowed(m.name.as_str()?)?;
                server
                    .variable(name)
                    .is_some_and(|v| v.used)
                    .then_some((name, m.value))
            })
    }
    /// The fields of this choice that decided the destination, as JSON text: the `url`
    /// that named the server, and the variables its URL substitutes.
    pub fn applied(&self, server: &Server) -> Option<String> {
        let variables = self.kept(server);
        if self.url.is_none() && variables.is_empty() {
            return None;
        }
        let mut text = String::from("{");
        if let Some(url) = self.url.as_deref() {
            text.push_str("\"url\":");
            text.push_str(&serde_json_compat::to_string(url).ok()?);
        }
        if !variables.is_empty() {
            if self.url.is_some() {
                text.push(',');
            }
            text.push_str("\"variables\":");
            text.push_str(&object(variables.into_iter()));
        }
        text.push('}');
        Some(text)
    }
}
/// A member name as context spells it. Names always borrow, so none is lost here.
fn borrowed(name: Cow<'_, str>) -> Option<&str> {
    match name {
        Cow::Borrowed(name) => Some(name),
        Cow::Owned(_) => None,
    }
}
/// A JSON object of members named by `name`, with values already spelled as JSON text.
fn object<'t>(members: impl Iterator<Item = (&'t str, String)>) -> String {
    let mut text = String::from("{");
    for (i, (name, value)) in members.enumerate() {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&quoted(name));
        text.push(':');
        text.push_str(&value);
    }
    text.push('}');
    text
}
/// The server a call uses when the caller names none: the only one, or of the schemes
/// Swagger 2.0 declares `https` when present, else `http` (OA20-049). Several 3.x
/// servers are asked about instead (OA31-088).
fn unasked(servers: &[Server]) -> Option<&Server> {
    match servers {
        [only] => Some(only),
        [first, ..] if first.swagger => ["https:", "http:"]
            .into_iter()
            .find_map(|scheme| servers.iter().find(|s| s.url.starts_with(scheme))),
        _ => None,
    }
}
/// What the caller's `server` decides.
pub(crate) enum Chosen<'s, 'c> {
    /// One effective server, with the caller's values for it.
    Server(&'s Server, Choice<'c>),
    /// No server is used unasked and `server.url` names none, or it names no effective
    /// server: the caller chooses among these declared servers, in document order, each of
    /// which admits the variables already supplied, which are asked for again (each name
    /// and value as JSON text) when some offered URL substitutes them, or supplies a base
    /// URL of its own.
    Ask(Vec<&'s Server>, Vec<(&'c str, String)>),
    /// The server elected, or the only kind offered, needs a base URL of the caller's own.
    BaseUrl(Option<&'static str>),
    AmbiguousUrl,
}
/// The base URL to disclose when the server a call uses unasked elects a loopback host
/// with its default variables.
pub(crate) fn unasked_loopback(servers: &[Server], target_bytes: usize) -> Option<String> {
    unasked(servers)?;
    let Chosen::Server(server, choice) = choose(servers, None, false).ok()? else {
        return None;
    };
    if server.ambiguous {
        return None;
    }
    let base = server.target(&choice, target_bytes).ok()?.base;
    let url = url::Url::parse(&base).ok()?;
    crate::context::loopback_host(url.host()?).then_some(base)
}

/// Choose one effective server from the caller's checked `server`. A `url` naming no
/// usable effective server, or a variable the chosen server does not declare or whose
/// value its `enum` excludes, refuses. So does a list whose every server names a scheme
/// the kinds exclude (OA31-093), for which only a base URL of the caller's own, read
/// before any server is chosen, can stand.
pub(crate) fn choose<'s, 'c>(
    servers: &'s [Server],
    point: Option<JsonRef<'c>>,
    caller_base_url: bool,
) -> Result<Chosen<'s, 'c>, Stop> {
    if !servers.is_empty() && servers.iter().all(|s| s.excluded && !s.ambiguous) {
        return Err(refused_because(
            "server-scheme-excluded",
            crate::reason::of("server-scheme-excluded").said().into(),
            crate::Remedy::context("/server/baseUrl"),
        ));
    }
    let url = point.and_then(|p| p.get("url")).and_then(|u| u.as_str());
    let variables = point.and_then(|p| p.get("variables"));
    let named = url
        .as_deref()
        .map(|url| servers.iter().find(|s| s.url == url));
    let server = match named.unwrap_or_else(|| unasked(servers)) {
        Some(server) => server,
        // Several servers and none named, or a `url` naming no effective server, which
        // the current document may no longer declare: the caller chooses again.
        None => {
            // Only declarations that admit the variables already supplied are offered, and
            // those variables are asked for again, so an answer keeps them.
            let offered: Vec<&Server> = servers
                .iter()
                .filter(|s| s.usable && s.unadmitted(variables).is_none())
                .collect();
            if offered.is_empty() {
                if servers.iter().any(|s| s.ambiguous) {
                    return Ok(Chosen::AmbiguousUrl);
                }
                if let Some(server) = servers
                    .iter()
                    .find(|s| s.needs_base && s.unadmitted(variables).is_none())
                {
                    return Ok(Chosen::BaseUrl(server.base_url_defect()));
                }
                // A usable server's reason, or any server's when none is usable.
                let usable = servers.iter().any(|s| s.usable);
                let mut reasons = servers
                    .iter()
                    .filter(|s| s.usable || !usable)
                    .filter_map(|s| s.unadmitted(variables));
                return Err(refused_because(
                    "server-variables-unadmitted",
                    reasons
                        .next()
                        .unwrap_or_else(|| "No effective server can be used (OA31-088).".into()),
                    crate::Remedy::context("/server/variables"),
                ));
            }
            let kept: Vec<_> = variables
                .into_iter()
                .flat_map(|v| v.members().into_iter().flatten())
                .filter(|m| {
                    m.name.as_str().is_some_and(|name| {
                        offered
                            .iter()
                            .any(|s| s.variable(&name).is_some_and(|v| v.used))
                    })
                })
                .collect();
            let kept = kept
                .into_iter()
                .filter_map(|m| Some((borrowed(m.name.as_str()?)?, m.value.text().into_owned())))
                .collect();
            return Ok(Chosen::Ask(offered, kept));
        }
    };
    if server.ambiguous {
        return Ok(Chosen::AmbiguousUrl);
    }
    if let Some(reason) = server.unadmitted(variables) {
        return Err(refused_because(
            "server-variables-unadmitted",
            reason,
            crate::Remedy::context("/server/variables"),
        ));
    }
    if server.needs_base {
        return Ok(Chosen::BaseUrl(server.base_url_defect()));
    }
    if !server.usable {
        let remedy = if caller_base_url {
            crate::Remedy::context("/server/baseUrl")
        } else if let Some(remedy) = server.defect_remedy() {
            remedy
        } else {
            crate::Remedy::context("/server/url")
        };
        return Err(crate::stop::classified(
            "server-unusable",
            server.failure_message(),
            server.refusal_class,
            remedy,
        ));
    }
    Ok(Chosen::Server(server, Choice { url, variables }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn templates_substitute_like_the_client() {
        let value = |name: &str| match name {
            "a" => Some("x"),
            "b" => Some("y"),
            "bad" => Some("{"),
            _ => None,
        };
        let unbounded = usize::MAX;
        assert_eq!(
            substitute("https://{a}.test/{b}", value, unbounded).as_deref(),
            Some("https://x.test/y")
        );
        assert_eq!(
            substitute("https://plain.test", value, unbounded).as_deref(),
            Some("https://plain.test")
        );
        for template in [
            "https://{a.test",
            "https://a}.test",
            "https://{a}}.test",
            "https://{c}.test",
            "https://{bad}.test",
        ] {
            assert!(
                substitute(template, value, unbounded).is_none(),
                "{template}"
            );
        }
        // The expanded URL, 16 bytes here, is never longer than the budget.
        assert_eq!(
            substitute("https://{a}.test/{b}", value, 16).as_deref(),
            Some("https://x.test/y")
        );
        assert!(substitute("https://{a}.test/{b}", value, 15).is_none());
    }
    #[test]
    fn destinations_resolve_relative_urls_against_their_base() {
        let base = Some("https://docs.test/api/openapi.json");
        let origin = |url: &str, base: Option<&str>| {
            resolved(url, base)
                .and_then(|url| normalized(&url))
                .and_then(Destination::of)
                .map(|d| d.canonical)
        };
        assert_eq!(origin("/v1", base).as_deref(), Some("https://docs.test"));
        assert_eq!(origin("v1", base).as_deref(), Some("https://docs.test"));
        assert_eq!(
            origin("//other.test:8443/v1", base).as_deref(),
            Some("https://other.test:8443")
        );
        assert_eq!(
            origin("http://plain.test", None).as_deref(),
            Some("http://plain.test")
        );
        assert!(origin("/v1", None).is_none());
        assert!(origin("https://q.test/?a=1", None).is_none());
        assert!(origin("https://f.test/#x", None).is_none());
        assert!(origin("ftp://f.test/", None).is_none());
        assert!(origin("/v1", Some("urn:example:doc")).is_none());
        // Only the scheme, host and port may change; the path is read as written.
        assert_eq!(
            normalized("HTTPS://B\u{fc}cher.Example:443").as_deref(),
            Some("https://xn--bcher-kva.example/")
        );
        assert_eq!(
            normalized("http://127.1:80/v1/").as_deref(),
            Some("http://127.0.0.1/v1/")
        );
        for unsendable in [
            "https://a.test/v 1",
            "https://a.test/v1/../v2",
            "https://a.test/a\\b",
            "https://user@a.test",
        ] {
            assert!(normalized(unsendable).is_none(), "{unsendable}");
        }
    }

    use crate::{ErrorKind, Kind, Options, analysis};
    use openbindings::JsonValue;
    use serde_json_compat::{Value as Json, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts how often it is asked, and reports cancellation from its `cancel_at`th ask.
    #[derive(Default)]
    struct Asked {
        asked: AtomicUsize,
        cancel_at: Option<usize>,
    }
    impl WorkControl for Asked {
        fn is_cancelled(&self) -> bool {
            let asked = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
            self.cancel_at.is_some_and(|at| asked >= at)
        }
    }
    fn prepare(document: &Json, control: &Asked) -> Result<analysis::Prepared, crate::Error> {
        let content = JsonValue::parse(json!({"document": document}).to_string()).unwrap();
        analysis::prepare(
            Kind::OpenApi31,
            &content,
            &Options::default(),
            control,
            &dynamic_openapi_client::Cancellation::default(),
        )
    }
    fn get() -> Json {
        json!({"get": {"responses": {"204": {"description": "empty"}}}})
    }
    fn urls(prefix: &str, n: usize) -> Vec<Json> {
        (0..n)
            .map(|i| json!({"url": format!("https://{prefix}{i}.example.test")}))
            .collect()
    }
    fn servers(prepared: &analysis::Prepared, path: &str, method: &str) -> Arc<[Server]> {
        let unit = prepared
            .units
            .iter()
            .find(|u| {
                u.operation.path() == path
                    && u.operation.method().as_str().eq_ignore_ascii_case(method)
            })
            .unwrap();
        unit.profile.as_ref().ok().unwrap().servers.clone()
    }

    #[test]
    fn each_list_is_analyzed_once_and_shared_by_the_operations_inheriting_it() {
        // 30 distinct root servers, the first ten declared twice alike.
        let mut root = urls("root", 30);
        root.extend(urls("root", 10));
        let mut paths = serde_json_compat::Map::new();
        for n in 0..300 {
            paths.insert(format!("/r{n}"), get());
        }
        for item in ["a", "b"] {
            let mut declared = get();
            declared["put"] = declared["get"].clone();
            declared["servers"] = json!(urls(item, 5));
            paths.insert(format!("/{item}"), declared);
        }
        let mut own = get();
        own["get"]["servers"] = json!(urls("own", 3));
        paths.insert("/own".into(), own);
        let document = json!({
            "openapi": "3.1.2",
            "info": {"title": "Shared lists", "version": "1"},
            "servers": root,
            "paths": paths
        });
        let prepared = prepare(&document, &Asked::default()).unwrap();
        // Every declaration is examined once, however many operations inherit its list.
        assert_eq!(prepared.servers_examined, 40 + 5 + 5 + 3);
        let shared = servers(&prepared, "/r0", "get");
        assert_eq!(shared.len(), 30);
        for n in 0..300 {
            assert!(Arc::ptr_eq(
                &shared,
                &servers(&prepared, &format!("/r{n}"), "get")
            ));
        }
        assert_eq!(Arc::strong_count(&shared), 300 + 1);
        let a = servers(&prepared, "/a", "get");
        assert!(Arc::ptr_eq(&a, &servers(&prepared, "/a", "put")));
        assert!(!Arc::ptr_eq(&a, &servers(&prepared, "/b", "get")));
        assert!(!Arc::ptr_eq(&a, &shared));
        assert_eq!(servers(&prepared, "/own", "get").len(), 3);
    }

    #[test]
    fn server_analysis_checks_cancellation_between_declarations() {
        let document = json!({
            "openapi": "3.1.2",
            "info": {"title": "Cancelled", "version": "1"},
            "servers": urls("s", 2000),
            "paths": {"/x": get()}
        });
        let finished = Asked::default();
        prepare(&document, &finished).unwrap();
        // At least one check per declaration.
        let asked = finished.asked.load(Ordering::Relaxed);
        assert!(asked > 2000, "{asked}");
        // Cancelled halfway through the list, analysis stops at that check.
        let halfway = Asked {
            cancel_at: Some(asked / 2),
            ..Default::default()
        };
        let error = prepare(&document, &halfway).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::Cancelled);
        assert_eq!(halfway.asked.load(Ordering::Relaxed), asked / 2);
    }

    #[test]
    fn servers_collapse_when_their_variables_are_equal() {
        let document = |variables: serde_json_compat::Value| {
            json!({
                "openapi": "3.1.2",
                "info": {"title": "Duplicates", "version": "1"},
                "servers": [
                    {"url": "https://h.example.test/{v}", "variables": {"v": {"default": "d"}}},
                    {"url": "https://h.example.test/{v}", "variables": variables}
                ],
                "paths": {"/x": get()}
            })
        };
        for (later, ambiguous) in [
            (json!({"v":{"default":"d"}}), false),
            (json!({"v":{"default":"d","description":"other"}}), true),
        ] {
            let source = prepare(&document(later), &Asked::default()).unwrap();
            let shared = servers(&source, "/x", "get");
            assert_eq!(shared.len(), 1);
            assert_eq!(shared[0].ambiguous, ambiguous);
        }
    }

    #[test]
    fn variables_are_looked_up_by_name_however_many_are_declared() {
        const N: usize = 20_000;
        let mut template = "https://{v0}.example.test".to_owned();
        let mut declared = serde_json_compat::Map::new();
        let mut supplied = serde_json_compat::Map::new();
        for i in 0..N {
            if i > 0 {
                template.push_str(&format!("/{{v{i}}}"));
            }
            declared.insert(format!("v{i}"), json!({"default": "d"}));
            supplied.insert(format!("v{i}"), json!(format!("s{i}")));
        }
        let variables = Value::parse(
            Json::Object(declared).to_string(),
            dynamic_openapi_client::Limits::default(),
        )
        .unwrap();
        let control = Asked::default();
        // Lookups by name are under test here; the target budget is tested on its own.
        let unbounded = usize::MAX;
        let server = declare(
            template,
            Some(&variables),
            &mut || None,
            unbounded,
            false,
            &control,
        )
        .unwrap();
        assert!(server.usable);
        assert_eq!(server.variables.len(), N);
        assert!(server.variables.values().all(|v| v.used));
        // Unresolved until the choice is known, the destination follows the supplied value.
        let none = Choice {
            url: None,
            variables: None,
        };
        assert_eq!(
            server.target(&none, unbounded).unwrap().canonical,
            "https://d.example.test"
        );
        let point = JsonValue::parse(json!({"variables": supplied}).to_string()).unwrap();
        let servers = [server];
        let Ok(Chosen::Server(chosen, choice)) = choose(&servers, Some(point.view()), true) else {
            panic!("the one server is chosen");
        };
        assert_eq!(
            chosen.target(&choice, unbounded).unwrap().canonical,
            "https://s0.example.test"
        );
    }
}
