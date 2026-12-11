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
use crate::Message;
use crate::stop::{Stop, quoted, refused_because};
use crate::{Error, ErrorKind, check, context::Destination};
use dynamic_openapi_client::{Cancellation, Document, Operation, exact::Value, uri};
use openbindings::{JsonRef, JsonValue, WorkControl};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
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
    unsendable_default: bool,
    /// Why it cannot, as a refusal says it, when it cannot.
    unusable: &'static str,
    refusal_class: crate::RefusalClass,
    /// The rule that makes this declaration unusable for all variable choices.
    defect_rule: Option<&'static str>,
    defect_pointer: Option<String>,
    missing_variable: Option<String>,
    /// Whether the URL is relative with no base, or resolves against its base to a URL
    /// that is not `http` or `https`: only a base URL of the caller's own can stand for it.
    needs_base: bool,
    /// Whether the URL as written names a scheme other than `http` or `https`, a server the
    /// kinds exclude (OA31-093, OA31-132).
    excluded: bool,
    /// Whether the declaration is in a resource obtained by reference, not the entry
    /// document. Such a server is live input: see [`Server::admits_live`].
    live: bool,
    /// The variables of later declarations of the same URL that elect differently: they
    /// declare other variables, allow other values, or give a variable the URL uses another
    /// default. Declarations that elect alike were collapsed into the first when the list
    /// was analyzed. The URL elects one server only when every declaration allows the
    /// supplied values and they make every declaration expand to the same URL: see
    /// [`Server::admits`] and [`Server::undecided`].
    duplicates: Vec<BTreeMap<String, Variable>>,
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
        let mut message = Message::from("The server ")
            .value(self.quoted_url())
            .fixed(" cannot be used: ")
            .fixed(if self.excluded {
                SCHEME_EXCLUDED
            } else {
                self.unusable
            })
            .fixed(".");
        if let Some(name) = &self.missing_variable {
            message.push(
                &Message::from(" The undeclared variable is ")
                    .value(quoted(name))
                    .fixed("."),
            );
        }
        message
    }

    fn defect_remedy(&self) -> Option<crate::Remedy> {
        self.defect_pointer.as_ref().map(|pointer| {
            let target = if let (Some(name), Some(server)) =
                (&self.missing_variable, pointer.strip_suffix("/url"))
            {
                format!("{server}/variables/{}", crate::request::pointer_token(name))
            } else {
                pointer.clone()
            };
            crate::Remedy::description(target)
        })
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
        let variables = |declared: &BTreeMap<String, Variable>, n: usize| {
            declared.iter().fold(n, |n, (name, v)| {
                v.allowed.iter().flatten().fold(
                    n.saturating_add(name.len() + v.default.len() + 64),
                    |n, (a, _)| n.saturating_add(a.len() + 40),
                )
            })
        };
        let duplicates = self.duplicates.iter().fold(0usize, |n, declared| {
            variables(declared, n.saturating_add(64))
        });
        let own = self.url.len()
            + self.description.as_ref().map_or(0, String::len)
            + self.defect_pointer.as_ref().map_or(0, String::len)
            + self.missing_variable.as_ref().map_or(0, String::len)
            + self
                .target
                .as_ref()
                .map_or(0, |d| d.base.len() + d.canonical.len() + d.client.len())
            + 64;
        variables(&self.variables, duplicates.saturating_add(own))
    }
    /// The server as a challenge offers it, with the variables a caller may give it: each
    /// its URL substitutes, by name, with the values every declaration of the URL allows and
    /// the default they share (OA31-088, OA31-089). A variable a later declaration of the URL
    /// does not declare, or one no value satisfies every declaration of, cannot be given, so
    /// it is not offered.
    pub fn declared(&self) -> crate::challenge::Declared<'_> {
        let variables = self
            .variables
            .iter()
            .filter(|(_, variable)| variable.used)
            .filter_map(|(name, variable)| {
                let mut allowed: Option<Vec<&str>> = variable.allowed.as_ref().map(listed);
                let mut default = Some(variable.default.as_str());
                for declared in &self.duplicates {
                    let other = declared.get(name)?;
                    if let Some(limit) = &other.allowed {
                        allowed = Some(match allowed {
                            None => listed(limit),
                            Some(values) => values
                                .into_iter()
                                .filter(|value| limit.contains_key(*value))
                                .collect(),
                        });
                    }
                    if other.default != variable.default {
                        default = None;
                    }
                }
                if allowed.as_ref().is_some_and(Vec::is_empty) {
                    return None;
                }
                Some(crate::challenge::Variable {
                    name,
                    allowed,
                    default,
                })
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
        let absolute = expanded
            .as_deref()
            .and_then(|url| resolved(url, self.base.as_deref()));
        let target = absolute
            .as_deref()
            .and_then(normalized)
            .and_then(Destination::of);
        if let (Some(expanded), Some(absolute)) = (expanded.as_deref(), absolute.as_deref())
            && target.is_none()
            && !self.variables.is_empty()
            && let Some(stop) = self.path_variable_refusal(choice, expanded, absolute)
        {
            return Err(stop);
        }
        target.ok_or_else(|| self.unsendable(choice, target_bytes))
    }
    /// The refusal of a choice of this server whose URL cannot be sent.
    fn unsendable(&self, choice: &Choice<'_>, target_bytes: usize) -> Stop {
        let mut message = Message::from("The server ")
            .value(self.quoted_url())
            .fixed(concat!(
                " with the variables chosen does not resolve to an http or ",
                "https URL with no userinfo, query or fragment, within ",
                "limits.target_bytes, ",
            ))
            .value(target_bytes)
            .fixed(", so no request can be sent to it (OA31-091, OA31-093)");
        let mut defaults = self
            .variables
            .iter()
            .filter(|(name, v)| {
                self.unsendable_default && v.used && choice.supplied(name).is_none()
            })
            .peekable();
        if defaults.peek().is_some() {
            message.push_str(". To replace the default values, set ");
            message.push(&Message::join(
                defaults.map(|(name, _)| Message::from("server.variables.").value(name)),
                ", ",
            ));
            message.push_str(".");
        } else {
            message.push_str(". Change the values in context server.variables or choose another server with server.url.");
        }
        refused_because(
            "server-url-unsendable",
            message,
            crate::Remedy::context("/server/variables").stated(),
        )
    }
    fn value<'a>(&'a self, choice: &Choice<'a>, name: &str) -> Option<&'a str> {
        choice
            .supplied(name)
            .or_else(|| self.variable(name).map(|v| v.default.as_str()))
    }

    fn path_variable_refusal(
        &self,
        choice: &Choice<'_>,
        expanded: &str,
        absolute: &str,
    ) -> Option<Stop> {
        let parsed = url::Url::parse(absolute).ok()?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || expanded.contains('\\')
        {
            return None;
        }
        let (_, tail) = absolute.split_once("://")?;
        let raw_path = tail.find('/').map_or("/", |at| &tail[at..]);
        if raw_path == parsed.path() {
            return None;
        }
        let authority = if self::absolute(expanded) {
            Some(expanded.split_once("://")?.1)
        } else {
            expanded.strip_prefix("//")
        };
        let path = authority.map_or(expanded, |tail| tail.find('/').map_or("", |at| &tail[at..]));
        let path_start = expanded.len() - path.len();
        let mut start = path_start;
        let mut dots = path
            .split('/')
            .filter_map(|part| {
                let range = start..start + part.len();
                start = range.end + 1;
                dot_segment(part).then_some(range)
            })
            .peekable();
        let mut offset = 0;
        let mut variables = BTreeSet::new();
        let mut spaces = BTreeSet::new();
        let mut empty_piece = false;
        for piece in pieces(&self.url)? {
            match piece {
                Piece::Literal(text) => offset += text.len(),
                Piece::Variable(name) => {
                    let end = offset + self.value(choice, name)?.len();
                    while dots.peek().is_some_and(|range| {
                        range.end < offset || (range.end == offset && end > offset)
                    }) {
                        dots.next();
                    }
                    if dots.peek().is_some_and(|range| {
                        range.start < end || (offset == end && range.start == end)
                    }) {
                        variables.insert(name);
                        empty_piece |= offset == end;
                    }
                    if end > path_start && expanded[offset.max(path_start)..end].contains(' ') {
                        spaces.insert(name);
                    }
                    offset = end;
                }
            }
        }
        let change = if variables.is_empty() && !spaces.is_empty() && parsed.path().contains("%20")
        {
            variables = spaces;
            ", the URL parser percent-encodes a space supplied by "
        } else if empty_piece {
            ", the URL parser removes a dot segment formed by "
        } else {
            ", the URL parser removes a dot segment supplied by "
        };
        if variables.is_empty() {
            return None;
        }
        let pointers: Vec<_> = variables
            .iter()
            .map(|name| format!("/server/variables/{}", crate::request::pointer_token(name)))
            .collect();
        let message = Message::from("For server ")
            .value(self.quoted_url())
            .fixed(change)
            .part(&Message::join(
                variables.into_iter().map(|name| {
                    Message::from(if choice.supplied(name).is_some() {
                        "the chosen value for "
                    } else {
                        "the default for "
                    })
                    .value(crate::stop::quoted(name))
                }),
                ", ",
            ))
            .fixed(", changing the request path (OA31-091, OA31-093). Set context at ")
            .part(&Message::join(
                pointers
                    .iter()
                    .map(|pointer| Message::default().value(pointer)),
                " and ",
            ))
            .fixed(".");
        let target = match pointers.as_slice() {
            [pointer] => pointer.clone(),
            _ => "/server/variables".to_owned(),
        };
        Some(refused_because(
            "server-url-unsendable",
            message,
            crate::Remedy::context(target).stated(),
        ))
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
            join(
                &parts,
                |name| {
                    values
                        .get(name)
                        .copied()
                        .filter(|v| !v.contains(['{', '}']))
                },
                target_bytes,
            )
            .ok()
            .and_then(|url| resolved(&url, base))
            .and_then(|url| normalized(&url))
            .and_then(Destination::of)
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
    /// The variables a choice must still supply, when this URL is declared more than once
    /// with different variables and the supplied values leave the declarations expanding to
    /// different URLs: then no server is elected, and these are asked for. Empty when the
    /// URL elects one server.
    ///
    /// Every expansion this builds, the first declaration's and each later one's, is charged
    /// against one budget of `target_bytes` for the whole call: past it the call refuses,
    /// however many declarations the URL has.
    pub fn undecided(&self, choice: &Choice<'_>, target_bytes: usize) -> Result<Vec<&str>, Stop> {
        if self.duplicates.is_empty() {
            return Ok(Vec::new());
        }
        let pieces = pieces(&self.url).ok_or_else(|| self.unsendable(choice, target_bytes))?;
        let mut remaining = target_bytes;
        let mut expand = |declared: &BTreeMap<String, Variable>| {
            let value = |name: &str| {
                choice
                    .supplied(name)
                    .or_else(|| declared.get(name).map(|v| v.default.as_str()))
            };
            match join(&pieces, value, remaining) {
                Ok(url) => {
                    remaining -= url.len();
                    Ok(Some(url))
                }
                Err(Unjoined::Unusable) => Ok(None),
                Err(Unjoined::TooLong) => Err(refused_because(
                    "target-limit",
                    Message::from("The expansions of the server ")
                        .value(self.quoted_url())
                        .fixed(" declared more than once pass the client's limits.target_bytes, ")
                        .value(target_bytes)
                        .fixed("."),
                    crate::Remedy::implementation_limit("limits.target_bytes"),
                )),
            }
        };
        let first = expand(&self.variables)?;
        let mut alike = first.is_some();
        for declared in &self.duplicates {
            if !alike {
                break;
            }
            alike = expand(declared)? == first;
        }
        if alike {
            return Ok(Vec::new());
        }
        // The variables the URL uses that the choice does not supply.
        Ok(self
            .variables
            .iter()
            .filter(|(name, v)| v.used && choice.supplied(name).is_none())
            .map(|(name, _)| name.as_str())
            .collect())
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
        choice.url == Some(self.url.as_str())
            && self.authority_variables().is_some_and(|names| {
                names.iter().all(|name| {
                    choice
                        .variables
                        .and_then(|v| v.get(name))
                        .is_some_and(|v| v.as_str().is_some())
                })
            })
    }
    /// The variables in the scheme and authority of an absolute URL template, `None` when
    /// the template does not begin with a literal scheme, so its origin would come from a
    /// base rather than the caller.
    pub fn authority_variables(&self) -> Option<Vec<&str>> {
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
    /// Whether a choice's `variables` could apply to this server: every declaration of its
    /// URL declares each of them with a value its `enum` allows (OA31-089), so a value one
    /// declaration excludes is refused whichever declaration comes first.
    fn admits(&self, variables: Option<JsonRef<'_>>) -> bool {
        variables
            .into_iter()
            .flat_map(|v| v.members().into_iter().flatten())
            .all(|member| {
                let (Some(name), Some(value)) = (member.name.as_str(), member.value.as_str())
                else {
                    return false;
                };
                std::iter::once(&self.variables)
                    .chain(&self.duplicates)
                    .all(|declared| {
                        declared.get(name).is_some_and(|declared| {
                            declared
                                .allowed
                                .as_ref()
                                .is_none_or(|allowed| allowed.contains_key(value))
                        })
                    })
            })
    }
}

impl Server {
    /// Why a choice's `variables` cannot apply to this server ([`Server::admits`]), as a
    /// refusal says it (OA31-089): for the first variable context gives, in its order, that
    /// a declaration of the URL lacks, the variables the URL declares; for one whose value is
    /// not a string, its name; and for one whose value an `enum` excludes, its name and the
    /// values that `enum` allows. A name the URL does not declare comes from context alone
    /// and is never repeated, nor is any value context gives.
    fn unadmitted(&self, variables: Option<JsonRef<'_>>) -> Option<Message> {
        let url = self.quoted_url();
        let declarations = || std::iter::once(&self.variables).chain(&self.duplicates);
        for member in variables
            .into_iter()
            .flat_map(|v| v.members().into_iter().flatten())
        {
            let name = member.name.as_str().unwrap_or_default();
            if declarations().any(|declared| !declared.contains_key(name)) {
                let declared: Vec<String> = self.variables.keys().map(|n| quoted(n)).collect();
                return Some(if declared.is_empty() {
                    Message::from("Context gives a server variable the server ")
                        .value(url)
                        .fixed(" does not declare; it declares none (OA31-089).")
                } else {
                    Message::from("Context gives a server variable the server ")
                        .value(url)
                        .fixed(" does not declare; it declares ")
                        .part(&Message::list(declared, ", "))
                        .fixed(" (OA31-089).")
                });
            }
            let Some(value) = member.value.as_str() else {
                return Some(
                    Message::from("Context gives the server variable ")
                        .value(quoted(name))
                        .fixed(" of ")
                        .value(url)
                        .fixed(" a value that is not a string (OA31-089)."),
                );
            };
            for declared in declarations() {
                if let Some(allowed) = declared.get(name).and_then(|v| v.allowed.as_ref())
                    && !allowed.contains_key(value)
                {
                    let allowed: Vec<String> = allowed.keys().map(|a| quoted(a)).collect();
                    return Some(
                        Message::from("Context gives the server variable ")
                            .value(quoted(name))
                            .fixed(" of ")
                            .value(url)
                            .fixed(" a value outside its enum, which allows ")
                            .part(&Message::list(allowed, ", "))
                            .fixed(" (OA31-089)."),
                    );
                }
            }
        }
        None
    }
}

/// One list's servers, shared by the operations whose effective list it is, or why none
/// of them can be used.
pub(crate) type Analyzed = Result<Arc<[Server]>, crate::analysis::ProfileFailure>;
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
    /// Server descriptions the client built.
    #[cfg(test)]
    pub described: usize,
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
            #[cfg(test)]
            described: 0,
        }
    }
    /// The effective servers in election order, one entry per distinct URL. Two
    /// declarations of one URL with different variables cannot be told apart by a choice,
    /// so that URL is unusable. `Ok(Err(_))` means none of them can be used; `Err` stops
    /// the whole source's analysis, for its budget or for cancellation. `path_item` is
    /// the operation's resolved Path Item chain, when the analysis established it.
    ///
    /// The effective list is found first, and the client describes its servers only when
    /// that list has not been analyzed yet, so each distinct list is described once however
    /// many operations inherit it.
    pub fn effective(
        &mut self,
        document: &Document,
        operation: &Operation,
        path_item: Option<&[Value]>,
        budget: &mut usize,
        control: &dyn WorkControl,
        cancellation: &Cancellation,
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
            }]),
            // The list the client elects for this operation, which it describes.
            Some(_)
                if operation
                    .inspect()
                    .servers
                    .is_some_and(|elected| identity(&elected) == key) =>
            {
                match operation.servers_with_cancellation(cancellation) {
                    Ok(described) => {
                        #[cfg(test)]
                        {
                            self.described += described.len();
                        }
                        Ok(described
                            .into_iter()
                            .map(|d| Declaration {
                                description: d.authored.first().and_then(description),
                                url_pointer: d.authored.first().map_or_else(
                                    || "/servers".to_owned(),
                                    |v| format!("{}/url", v.location().pointer),
                                ),
                                url: d.url,
                                variables: d.variables,
                            })
                            .collect())
                    }
                    Err(diagnostic) => {
                        match crate::analysis::stopped(&diagnostic, "description-limit") {
                            Some(error) => return Err(error),
                            None => Err(crate::analysis::ProfileFailure {
                                class: crate::analysis::declaration_class(&diagnostic),
                                .."operation-description-unavailable".into()
                            }),
                        }
                    }
                }
            }
            // A list a later level supplies because an earlier one is empty. The client
            // elects the first list present, so its Server Objects are read here.
            Some(list) => declared(&list).map_err(|code| crate::analysis::ProfileFailure {
                class: Some(crate::RefusalClass::Unusable),
                ..code.into()
            }),
        };
        let analyzed = match declarations {
            Ok(declarations) => {
                self.analyze(document, &declaring, declarations, budget, control)?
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
        described: Vec<Declaration>,
        budget: &mut usize,
        control: &dyn WorkControl,
    ) -> Result<Analyzed, Error> {
        // The first declaration of each URL, and the later declarations of that URL whose
        // variables are not the same JSON value. Later ones are dropped from the list.
        let mut consistent: Vec<Option<Vec<usize>>> = vec![None; described.len()];
        let mut first = BTreeMap::new();
        // A first declaration's variables as exact JSON, parsed once when a later
        // declaration of its URL is written differently.
        let mut parsed = BTreeMap::new();
        for (index, description) in described.iter().enumerate() {
            check(control)?;
            #[cfg(test)]
            {
                self.examined += 1;
            }
            match first.entry(description.url.as_str()) {
                Entry::Vacant(entry) => {
                    entry.insert(index);
                    consistent[index] = Some(Vec::new());
                }
                Entry::Occupied(entry) => {
                    let earlier = *entry.get();
                    let same = same_variables(
                        described[earlier].variables.as_ref(),
                        description.variables.as_ref(),
                        parsed.entry(earlier).or_default(),
                    );
                    if !same && let Some(differing) = &mut consistent[earlier] {
                        differing.push(index);
                    }
                }
            }
        }
        drop((first, parsed));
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
        // Each differing later declaration's variables, read before the list is consumed.
        let mut duplicates = BTreeMap::new();
        for (index, differing) in consistent.iter().enumerate() {
            for later in differing.iter().flatten() {
                check(control)?;
                duplicates.entry(index).or_insert_with(Vec::new).push(
                    declared_variables(
                        described[*later].variables.as_ref(),
                        self.openapi30,
                        control,
                    )?
                    .map(|variables| (described[*later].url_pointer.clone(), variables)),
                );
            }
        }
        for ((index, declaration), consistent) in described.into_iter().enumerate().zip(consistent)
        {
            if consistent.is_none() {
                continue;
            }
            check(control)?;
            let mut server = declare(
                declaration.url,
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
                if pieces(&server.url).is_none_or(|parts| {
                    parts.iter().any(|part| match part {
                        Piece::Variable(name) => {
                            name.is_empty()
                                || name.contains(['{', '}', '/', '?', '#'])
                                || !used.insert((*name).to_owned())
                        }
                        Piece::Literal(_) => false,
                    })
                }) {
                    server.usable = false;
                    server.needs_base = true;
                    server.target = None;
                    server.unusable = "its URL has a malformed or repeated variable (OA32-025)";
                    server.defect_rule = Some("OA32-025");
                }
            }
            server.description = declaration.description;
            if server.defect_rule.is_some() && server.defect_pointer.is_none() {
                server.defect_pointer = Some(declaration.url_pointer);
            }
            // A later declaration whose variables cannot be read leaves the URL unusable; one
            // that elects as the first does is the same server, so the common case compares
            // nothing on a call.
            match duplicates
                .remove(&index)
                .map(|d| d.into_iter().collect::<Result<Vec<_>, _>>())
            {
                None => {}
                Some(Ok(differing)) => {
                    if let Some((pointer, name)) = differing.iter().find_map(|(pointer, later)| {
                        server
                            .variables
                            .iter()
                            .find(|(name, variable)| variable.used && !later.contains_key(*name))
                            .map(|(name, _)| (pointer, name))
                    }) {
                        server.usable = false;
                        server.needs_base = false;
                        server.refusal_class = crate::RefusalClass::CannotBeSent;
                        server.unusable = "a later declaration of the same URL has an expression with no declared variable (OA31-089)";
                        server.defect_rule = Some("OA31-089");
                        server.defect_pointer = Some(pointer.clone());
                        server.missing_variable = Some(name.clone());
                    }
                    server.duplicates = differing
                        .into_iter()
                        .filter_map(|(_, later)| {
                            (!equivalent(&server.variables, &later)).then_some(later)
                        })
                        .collect();
                }
                Some(Err((rule, cause, pointer))) => {
                    server.usable = false;
                    server.needs_base = false;
                    server.refusal_class = crate::RefusalClass::Unusable;
                    server.unusable = match cause {
                        ENUM_WITHOUT_DEFAULT => {
                            "a later declaration of the same URL has a variable enum that does not contain its default (OA31-089)"
                        }
                        _ => {
                            "a later declaration of the same URL has variables that are not Server Variable Objects (OA31-023)"
                        }
                    };
                    server.defect_rule = Some(rule);
                    server.defect_pointer = Some(pointer);
                }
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
        let excluded = !servers.is_empty() && servers.iter().all(|s| s.excluded);
        Ok(
            if servers.iter().any(|s| s.usable || s.needs_base)
                || (excluded && self.caller_base_url)
            {
                Ok(Arc::from(servers))
            } else if excluded {
                Err("server-scheme-excluded".into())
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
pub(crate) const BASE_REPAIR: &str = " Supply a base URL of your own in context server.baseUrl.";
const SCHEME_EXCLUDED: &str =
    "its scheme is neither http nor https, which the kind excludes (OA31-093)";
/// Whether a later declaration of a URL elects exactly as the first does: it declares the
/// same variables, each allowing the same values, and gives each variable the URL uses the
/// same default. `first` carries which variables the URL uses.
fn equivalent(first: &BTreeMap<String, Variable>, later: &BTreeMap<String, Variable>) -> bool {
    first.len() == later.len()
        && first.iter().zip(later).all(|((name, a), (other, b))| {
            // The values each allows, whatever order the document lists them in.
            let same_values = match (&a.allowed, &b.allowed) {
                (None, None) => true,
                (Some(a), Some(b)) => a.keys().eq(b.keys()),
                _ => false,
            };
            name == other && same_values && (!a.used || a.default == b.default)
        })
}
/// One Server Object of an effective list: its URL as written, its `variables` and its
/// `description`.
struct Declaration {
    url: String,
    url_pointer: String,
    variables: Option<Value>,
    description: Option<String>,
}
/// A Server Object's `description`, when it is a string.
fn description(server: &Value) -> Option<String> {
    server
        .get("description")
        .and_then(|d| d.as_str().map(str::to_owned))
}
/// The Server Objects of a list, as the client describes them: each needs a string `url`.
fn declared(list: &Value) -> Result<Vec<Declaration>, &'static str> {
    let unavailable = "operation-description-unavailable";
    list.elements()
        .ok_or(unavailable)?
        .map(|server| {
            Ok(Declaration {
                url: server
                    .get("url")
                    .and_then(|url| url.as_str().map(str::to_owned))
                    .ok_or(unavailable)?,
                url_pointer: format!("{}/url", server.location().pointer),
                variables: server.get("variables"),
                description: description(&server),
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
        (Some(earlier), Some(later)) if earlier.raw() == later.raw() => true,
        (Some(earlier), Some(later)) => {
            let earlier = cache.get_or_insert_with(|| JsonValue::parse(earlier.raw()).ok());
            let later = JsonValue::parse(later.raw()).ok();
            matches!((earlier, later), (Some(a), Some(b)) if a.semantic_eq(&b) == Some(true))
        }
        _ => false,
    }
}
/// A value's identity among the prepared source's documents: the source text holding it
/// and the byte offset where the value starts there. It costs the same for any value.
fn identity(value: &Value) -> (usize, usize) {
    let offset = value.raw().as_ptr().addr() - value.source().as_ptr().addr();
    (value.source_context().id, offset)
}
fn charge(budget: &mut usize, bytes: usize) -> Result<(), Error> {
    *budget = budget.checked_sub(bytes).ok_or_else(|| {
        Error::new(
            ErrorKind::Limit,
            "result-limit",
            crate::Remedy::implementation_limit("result_bytes"),
        )
    })?;
    Ok(())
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
        unsendable_default: false,
        unusable: "",
        refusal_class: crate::RefusalClass::Unusable,
        defect_rule: None,
        defect_pointer: None,
        missing_variable: None,
        needs_base: false,
        excluded: false,
        live: false,
        duplicates: Vec::new(),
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
            server.missing_variable = missing.map(str::to_owned);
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
    let absolute = self::resolved(&resolved, base.as_deref());
    let target = absolute
        .as_deref()
        .and_then(normalized)
        .and_then(Destination::of);
    if target.is_none() {
        // A relative URL with no base, or one resolving to another scheme, needs a base URL.
        server.needs_base = relative
            && fluent_uri::UriRef::parse(resolved.as_ref())
                .is_ok_and(|u| u.query().is_none() && u.fragment().is_none())
            && absolute.as_deref().is_none_or(|url| {
                url::Url::parse(url).is_ok_and(|u| !matches!(u.scheme(), "http" | "https"))
            });
        let has_query = resolved.contains(['?', '#']);
        let fixed_dot_segment = has_fixed_dot_segment(&server.url);
        if templated
            && !server.excluded
            && !has_query
            && !fixed_dot_segment
            && !server.needs_base
            && server.has_sendable_substitution(base.as_deref(), target_bytes, control)?
        {
            server.usable = true;
            server.unsendable_default = true;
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
        } else if fixed_dot_segment {
            (
                crate::RefusalClass::CannotBeSent,
                "its URL path has a fixed dot segment that the URL parser removes (OA31-091)",
                Some("OA31-091"),
            )
        } else {
            (
                crate::RefusalClass::CannotBeSent,
                "its URL with its defaults does not resolve to an http or https URL with no userinfo, query or fragment that the URL parser leaves unchanged (OA31-091, OA31-093)",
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

/// Variables cannot remove a literal dot segment in a URL with a fixed HTTP(S) scheme.
fn has_fixed_dot_segment(url: &str) -> bool {
    let Some((scheme, tail)) = url.split_once("://") else {
        return false;
    };
    if !["http", "https"]
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
    {
        return false;
    }
    let Some(parts) = pieces(tail) else {
        return false;
    };
    // Replace variables with one ordinary character so only complete literal segments
    // can match, even when a variable name itself contains a slash.
    let shape: String = parts
        .into_iter()
        .map(|piece| match piece {
            Piece::Literal(text) => text,
            Piece::Variable(_) => "x",
        })
        .collect();
    shape.split('/').skip(1).any(dot_segment)
}

fn dot_segment(segment: &str) -> bool {
    [".", "..", "%2e", ".%2e", "%2e.", "%2e%2e"]
        .iter()
        .any(|dot| segment.eq_ignore_ascii_case(dot))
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
fn join<'a>(
    pieces: &[Piece<'_>],
    value: impl Fn(&str) -> Option<&'a str>,
    target_bytes: usize,
) -> Result<String, Unjoined> {
    let mut out = String::new();
    for piece in pieces {
        let text = match piece {
            Piece::Literal(text) => text,
            Piece::Variable(name) => value(name).ok_or(Unjoined::Unusable)?,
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
fn substitute<'a>(
    template: &str,
    value: impl Fn(&str) -> Option<&'a str>,
    target_bytes: usize,
) -> Option<String> {
    join(
        &pieces(template)?,
        |name| value(name).filter(|v| !v.contains(['{', '}'])),
        target_bytes,
    )
    .ok()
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
    url: Option<&'a str>,
    variables: Option<JsonRef<'a>>,
}
impl<'a> Choice<'a> {
    /// The value supplied for the variable `name`, if any.
    pub fn supplied(&self, name: &str) -> Option<&'a str> {
        self.variables
            .and_then(|v| v.get(name))
            .and_then(JsonRef::as_str)
    }
    /// The supplied variables the server's URL substitutes, each name and its value as JSON
    /// text, which a challenge requires again unchanged. A supplied value for a variable the
    /// URL does not use changes nothing and is left out, so a challenge never repeats it.
    pub fn kept(&self, server: &Server) -> Vec<(&'a str, &'a str)> {
        self.used(server)
            .map(|(name, value)| (name, value.text()))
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
                let name = m.name.as_str()?;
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
        if let Some(url) = self.url {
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
/// A JSON object of members named by `name`, with values already spelled as JSON text.
fn object<'t>(members: impl Iterator<Item = (&'t str, &'t str)>) -> String {
    let mut text = String::from("{");
    for (i, (name, value)) in members.enumerate() {
        if i > 0 {
            text.push(',');
        }
        text.push_str(&quoted(name));
        text.push(':');
        text.push_str(value);
    }
    text.push('}');
    text
}
/// What the caller's `server` decides.
pub(crate) enum Chosen<'s, 'c> {
    /// One effective server, with the caller's values for it.
    Server(&'s Server, Choice<'c>),
    /// Several servers are effective and `server.url` names none, or it names no effective
    /// server: the caller chooses among these declared servers, in document order, each of
    /// which admits the variables already supplied, which are asked for again (each name
    /// and value as JSON text) when some offered URL substitutes them, or supplies a base
    /// URL of its own.
    Ask(Vec<&'s Server>, Vec<(&'c str, &'c str)>),
    /// The server elected, or the only kind offered, needs a base URL of the caller's own.
    BaseUrl,
}
/// The base URL to disclose when the only effective server elects a loopback host
/// with its default variables.
pub(crate) fn sole_loopback(servers: &[Server], target_bytes: usize) -> Option<String> {
    let [_] = servers else { return None };
    let Chosen::Server(server, choice) = choose(servers, None, false).ok()? else {
        return None;
    };
    if !server.undecided(&choice, target_bytes).ok()?.is_empty() {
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
    if !servers.is_empty() && servers.iter().all(|s| s.excluded) {
        return Err(refused_because(
            "server-scheme-excluded",
            "Every effective server's scheme is neither http nor https, which the kind excludes (OA31-093); only a base URL of the caller's own in context server.baseUrl, where this host accepts one, can stand for them.".into(),
            crate::Remedy::description("/servers"),
        ));
    }
    let url = point.and_then(|p| p.get("url")).and_then(|u| u.as_str());
    let variables = point.and_then(|p| p.get("variables"));
    let named = url.map(|url| servers.iter().find(|s| s.url == url));
    let server = match named {
        Some(Some(server)) => server,
        None if servers.len() == 1 => &servers[0],
        // Several servers and none named, or a `url` naming no effective server, which
        // the current document may no longer declare: the caller chooses again.
        _ => {
            // Only declarations that admit the variables already supplied are offered, and
            // those variables are asked for again, so an answer keeps them.
            let offered: Vec<&Server> = servers
                .iter()
                .filter(|s| s.usable && s.admits(variables))
                .collect();
            if offered.is_empty() {
                if servers.iter().any(|s| s.needs_base && s.admits(variables)) {
                    return Ok(Chosen::BaseUrl);
                }
                // Each usable server's reason once by URL, or every server's when none is
                // usable.
                let usable = servers.iter().any(|s| s.usable);
                let mut reasons = Vec::new();
                for server in servers.iter().filter(|s| s.usable || !usable) {
                    if let Some(reason) = server.unadmitted(variables)
                        && !reasons.contains(&reason)
                    {
                        reasons.push(reason);
                    }
                }
                return Err(refused_because(
                    "server-variables-unadmitted",
                    if reasons.len() == 1 {
                        reasons.remove(0)
                    } else {
                        Message::from(
                            "No effective server admits the server variables context gives. ",
                        )
                        .part(&Message::join(reasons, " "))
                    },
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
                            .any(|s| s.variable(name).is_some_and(|v| v.used))
                    })
                })
                .collect();
            let kept = kept
                .into_iter()
                .filter_map(|m| Some((m.name.as_str()?, m.value.text())))
                .collect();
            return Ok(Chosen::Ask(offered, kept));
        }
    };
    if !server.admits(variables) {
        return Err(refused_because(
            "server-variables-unadmitted",
            server.unadmitted(variables).unwrap_or_else(|| {
                Message::from("Context gives the server ")
                    .value(server.quoted_url())
                    .fixed(" variables it does not admit (OA31-089).")
            }),
            crate::Remedy::context("/server/variables"),
        ));
    }
    if server.needs_base {
        return Ok(Chosen::BaseUrl);
    }
    if !server.usable {
        let mut message = server.failure_message();
        let remedy = if caller_base_url {
            message.push_str(BASE_REPAIR);
            crate::Remedy::context("/server/baseUrl").stated()
        } else if let Some(remedy) = server.defect_remedy() {
            remedy
        } else {
            message.push_str(" Name another effective server with context server.url.");
            crate::Remedy::context("/server/url").stated()
        };
        return Err(crate::stop::classified(
            "server-unusable",
            message,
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
        // Every declaration is examined once, however many operations inherit its list, and
        // the client describes each list once too.
        assert_eq!(prepared.servers_examined, 40 + 5 + 5 + 3);
        assert_eq!(prepared.servers_described, 40 + 5 + 5 + 3);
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
    fn declarations_that_elect_alike_collapse_and_a_call_builds_within_its_budget() {
        // 200 declarations of one URL, differing only in a description, are one server.
        let declare = |default: &dyn Fn(usize) -> String| -> Vec<Json> {
            (0..200)
                .map(|i| {
                    json!({"url": "https://h.example.test/{v}", "variables": {
                        "v": {"default": default(i), "description": format!("{i}")},
                        "unused": {"default": format!("{i}")}
                    }})
                })
                .collect()
        };
        let document = |servers: Vec<Json>| {
            json!({
                "openapi": "3.1.2",
                "info": {"title": "Duplicates", "version": "1"},
                "servers": servers,
                "paths": {"/x": get()}
            })
        };
        let alike = prepare(&document(declare(&|_| "d".into())), &Asked::default()).unwrap();
        let shared = servers(&alike, "/x", "get");
        assert_eq!(shared.len(), 1);
        assert!(shared[0].duplicates.is_empty());
        // Different defaults for the variable the URL uses keep every declaration.
        let differing =
            prepare(&document(declare(&|i| format!("d{i}"))), &Asked::default()).unwrap();
        let shared = servers(&differing, "/x", "get");
        assert_eq!(shared[0].duplicates.len(), 199);
        // A supplied value makes all 200 expansions `https://h.example.test/x`, 24 bytes
        // each, all built within one budget for the call.
        let point = JsonValue::parse(r#"{"variables":{"v":"x"}}"#).unwrap();
        let choice = Choice {
            url: None,
            variables: point.view().get("variables"),
        };
        assert_eq!(
            shared[0].undecided(&choice, 200 * 24).unwrap(),
            Vec::<&str>::new()
        );
        let Err(Stop::Refused(why)) = shared[0].undecided(&choice, 200 * 24 - 1) else {
            panic!("expected target limit")
        };
        assert_eq!(why.code(), "target-limit");
        assert_eq!(
            crate::test_reason::refusal_values(&why),
            [r#""https://h.example.test/{v}""#, "4799"]
        );
        // Without it the first two differ, and only they are built.
        let none = Choice {
            url: None,
            variables: None,
        };
        assert_eq!(shared[0].undecided(&none, 2 * 25).unwrap(), ["v"]);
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
