//! Reading a chosen set of public bindings never edits or regenerates their source.
mod back;
pub(crate) mod compare;
mod plan;
mod replies;
mod routes;
mod security;
mod unfilled;

use crate::{
    At, Edition, Exposed, Exposures, Found, Limit, Loss, Refused, Reply, Undeclared, Unfit,
    exposed::{QUERY, Slot},
    logins,
    parameters::{self, Key},
    place::Body,
    targets::{Side, Target, dispute},
    text::fits,
};
use back::{Back, Must};
use compare::{Schemas, judge};
use dynamic_openapi_client::{Cancellation, inspect};
use http::{Method, Response, StatusCode, header, request::Parts};
use openbindings::{ConformantDocument, JsonLimits, JsonValue};
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{KIND_31, KIND_32, OpenApi, Preflight, PreparedSource};
use plan::{Asked, Plan, plan, value};
use replies::Answers;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use unfilled::{Spot, Unfilled};

/// One binding to mount, with what its author decides about it. The key of a binding alone
/// stands for one without such decisions.
#[derive(Clone, Debug)]
pub struct Mount {
    key: String,
    accept: Vec<Loss>,
    success: Vec<u16>,
    variables: BTreeMap<String, String>,
}
impl Mount {
    /// The binding of this key.
    pub fn binding(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            accept: vec![],
            success: vec![],
            variables: BTreeMap::new(),
        }
    }
    /// Accepts something that a request here cannot say, or that is not read.
    pub fn accept(mut self, loss: Loss) -> Self {
        self.accept.push(loss);
        self
    }
    /// The status of a success, where the source declares several, or only `2XX` or
    /// `default`. It is that of a success with a value if the source declares content for it,
    /// and that of one without a value otherwise, so both can be stated.
    pub fn success(mut self, status: u16) -> Self {
        self.success.push(status);
        self
    }
    /// The value of a variable in the server URLs of the binding's source, for this whole
    /// mount. Without it the paths are compared with the variable's default, which
    /// [`Mounts::notes`] then names.
    pub fn server_variable(mut self, name: &str, value: &str) -> Self {
        self.variables.insert(name.to_owned(), value.to_owned());
        self
    }
}
impl From<&str> for Mount {
    fn from(key: &str) -> Self {
        Self::binding(key)
    }
}
impl From<String> for Mount {
    fn from(key: String) -> Self {
        Self::binding(&key)
    }
}

/// Existing routes at a host-selected mount. Hosts still authorize each request,
/// enforce its schema and choose how to fulfill declared failures.
pub struct Mounts {
    routes: Exposures,
    /// For each binding, what stands beside its route.
    kept: BTreeMap<String, Kept>,
    notes: Vec<String>,
}
struct Kept {
    /// Paths that a request can mean instead.
    reserved: Vec<String>,
    answers: Answers,
    back: Back,
    absent: Vec<Unfilled>,
    needed: Vec<(Spot, String)>,
    /// The API keys that a caller can send as cookies.
    cookies: Vec<Key>,
    security: Value,
}
/// A route in an existing description. No credentials or server are selected here.
pub struct Mounted<'a> {
    route: &'a Exposed,
    matched: &'a str,
    kept: &'a Kept,
}
impl Mounted<'_> {
    /// Original binding key, including any author-chosen name.
    pub fn binding(&self) -> &str {
        self.route.binding()
    }
    /// The operation to which this binding belongs.
    pub fn operation(&self) -> &str {
        self.route.operation()
    }
    /// The security requirements that apply here, as the source writes them: a list of
    /// alternatives, each with scheme names and their scopes. An operation's own list replaces
    /// that of the whole document. An empty list asks for no login, and `{}` among others is a
    /// call without one. The host looks up the schemes and checks the login and its scopes.
    /// Nothing here does.
    pub fn security(&self) -> &Value {
        &self.kept.security
    }
    /// The API keys that this request has in its query, as [`Exposed::query_keys`] gives them.
    /// The host checks them. No key is part of the input.
    pub fn query_keys(&self, request: &Parts) -> Vec<(&str, String)> {
        self.route.query_keys(request)
    }
    /// Decode the request at the matched path relative to the mount point. A request that has
    /// another value than a constant of the binding is no call of it, and neither is one with
    /// a parameter that the binding does not fill. `limits` hold as for [`Exposed::decode`].
    ///
    /// Some requests with an unfilled parameter are read all the same, and [`Mounts::notes`]
    /// names each case: where its name can also belong to a key or to a member that takes
    /// other names, where a member is the whole `Cookie` field, and a `User-Agent` that a caller's
    /// HTTP sends by itself.
    pub fn decode(
        &self,
        request: &Parts,
        path: &str,
        body: &[u8],
        limits: JsonLimits,
    ) -> Result<Option<JsonValue>, Refused> {
        if request.method != *self.route.method() {
            return Err(Refused {
                at: At::Path,
                status: StatusCode::METHOD_NOT_ALLOWED,
                message: "the method does not match the selected binding".into(),
            });
        }
        if self.matched != path || !request.uri.path().ends_with(path) {
            return Err(Refused {
                at: At::Path,
                status: StatusCode::BAD_REQUEST,
                message: "the request path changed after route selection".into(),
            });
        }
        self.kept.check_absent(request, self.route)?;
        self.kept.check_needed(request)?;
        let input = self.route.decode(request, path, body, limits)?;
        let rest = matches!(self.route.body, Body::Rest) && !body.is_empty();
        let given = self.route.nothing_is_empty || rest;
        self.kept.back.read(input, given)
    }
    /// The representation in which this request is answered, as [`Exposed::choose`] finds it
    /// among those that the source declares and this package writes.
    pub fn choose(&self, request: &Parts) -> Result<Reply<'_>, Refused> {
        self.route.choose(request)
    }
    /// The answer to a request that [`Self::decode`] or [`Self::choose`] refused, with the
    /// reason in the form that the source declares, as [`Exposed::refuse`] writes it. Where the
    /// source does not declare the status, it is the reason as plain text, and
    /// [`Mounts::notes`] says so. It is an error where the source declares another form, which
    /// the notes name too. [`Self::failure`] then gives an answer in that form.
    ///
    /// It is also an error where the binding's `failure` lists the status, as callers would
    /// read the reason as a value of the operation. There are two ways on. [`Self::failure`]
    /// answers with another status that the source declares and `failure` does not list.
    /// [`Self::outcome`] answers with this one, and a value that the output allows. The
    /// notes name each such status when the route is mounted.
    pub fn refuse(&self, why: &Refused) -> Result<Response<Vec<u8>>, Undeclared> {
        match self.kept.answers.is_value(why.status.as_u16()) {
            true => Err(Undeclared(format!(
                "{}: callers read it as a value of the operation, not as the reason of a refusal. Answer with Mounted::failure and another status, or with Mounted::outcome",
                why.status
            ))),
            false => self.route.refuse(why),
        }
    }
    /// Success with one value, or without a value, as [`Exposed::answer`] writes it. It is an
    /// error where the source declares no such success, and where it declares several
    /// representations. [`Self::choose`] gives the one for a request.
    pub fn answer(&self, value: Option<&JsonValue>) -> Result<Response<Vec<u8>>, Undeclared> {
        self.route.answer(value)
    }
    /// A value of the operation, or none, that comes with a status which the binding's
    /// `failure` lists. Callers read it as a value, not as a failure. A listed 401 is one only
    /// where no login of the source makes callers read it as a request to sign in, and a 407
    /// never is: callers take it for a proxy's. It is an error where the source requires a header
    /// field with that status, as no value fills one. [`Mounts::notes`] names each such status.
    pub fn outcome(
        &self,
        status: StatusCode,
        value: Option<&JsonValue>,
    ) -> Result<Response<Vec<u8>>, Undeclared> {
        self.kept.answers.outcome(status, value)
    }
    /// A failure in the host's own words. It comes back unchanged if the source declares it: by
    /// its status, its `Content-Type`, whether it has content, and each header field that is
    /// required. What the content says is **not** held against the declared schema. A 3xx is a
    /// failure too, and an error with a `Location`, which callers can follow (RFC 9110 §15.4).
    ///
    /// Where the source asks for a login, callers read a 401 as a request to sign in, also with
    /// a login that the host rejected, and also where the binding's `failure` lists 401 or
    /// `4XX`. Two cases differ if it is listed: the 401 follows a redirect, or the method is not
    /// safe, as with POST, and the caller cannot rule out that its request was sent twice. They
    /// read the content as a value of the operation then, and nothing here can see which case
    /// it is. So give a listed 401 a content that the operation's output allows.
    /// [`Mounts::notes`] names such a route.
    pub fn failure(&self, answer: Response<Vec<u8>>) -> Result<Response<Vec<u8>>, Undeclared> {
        self.kept.answers.failure(answer)
    }
}
/// Whether some place of the binding takes a pair of this name.
fn taken(route: &Exposed, at: At, name: &str) -> bool {
    let here = |slot: &Slot| slot.at == at && slot.takes(name);
    route.slots.iter().any(here)
}
/// The names of the cookies in a request.
fn cookies(request: &Parts) -> impl Iterator<Item = &str> {
    let lines = request.headers.get_all(header::COOKIE).iter();
    let pairs = lines.flat_map(|line| line.as_bytes().split(|byte| *byte == b';'));
    pairs.filter_map(|pair| {
        let name = pair.split(|byte| *byte == b'=').next()?;
        std::str::from_utf8(name.trim_ascii()).ok()
    })
}
impl Kept {
    /// A parameter that the source declares and the binding does not fill is not dropped. A
    /// name can also belong to another place or to a key, and then it is read as that: the
    /// binding's own callers mean it so. The notes name each such case (see [`Unfilled::crossing`]).
    fn check_absent(&self, request: &Parts, route: &Exposed) -> Result<(), Refused> {
        let of = |spot: Spot| {
            let all = self.absent.iter().filter(move |it| it.spot == spot);
            all.flat_map(Unfilled::names)
        };
        let no = |at: At, name: &str, place: &str| {
            let why = format!("{name} in the {place} is not taken at this address");
            Err(Refused::new(at, why))
        };
        let key = |keys: &[Key], name: &str| keys.iter().any(|key| key.name == name);
        if of(Spot::Query).next().is_some() {
            let others = parameters::names(request).filter(|name| {
                let fixed = route.fixed.iter().any(|(it, _)| it == name);
                !fixed && !key(&route.keys, name) && !taken(route, At::Query, name)
            });
            for name in others {
                let one = |it: &&str| {
                    let rest = name.strip_prefix(*it);
                    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('['))
                };
                if let Some(name) = of(Spot::Query).find(one) {
                    return no(At::Query, name, "query");
                }
            }
        }
        if let Some(name) = of(Spot::Whole).next()
            && let Some(query) = request.uri.query()
        {
            let mut names = parameters::names(request);
            if query.is_empty() || names.any(|it| !key(&route.keys, &it)) {
                return no(At::Query, name, "query");
            }
        }
        if let Some(name) = of(Spot::Header).find(|name| request.headers.contains_key(*name)) {
            return no(At::Header, name, "header");
        }
        if of(Spot::Cookie).next().is_some() {
            let mut others = cookies(request)
                .filter(|name| !key(&self.cookies, name) && !taken(route, At::Cookie, name));
            if let Some(name) = others.find(|name| of(Spot::Cookie).any(|it| it == *name)) {
                return no(At::Cookie, name, "cookie");
            }
        }
        Ok(())
    }
    /// A parameter that the source requires and only a login supplies. A caller without that
    /// login cannot send the request (OA31-098).
    fn check_needed(&self, request: &Parts) -> Result<(), Refused> {
        for (spot, name) in &self.needed {
            let (at, there) = match spot {
                Spot::Header => (At::Header, request.headers.contains_key(name)),
                Spot::Cookie => (At::Cookie, cookies(request).any(|it| it == name)),
                _ => (At::Query, parameters::names(request).any(|it| it == *name)),
            };
            if !there {
                let why = format!("{name} in the {} is missing", at.name());
                return Err(Refused::new(at, why));
            }
        }
        Ok(())
    }
}

/// One source of the document, read once for all its bindings.
struct Source {
    prepared: PreparedSource,
    schemas: Result<Schemas, String>,
    edition: Edition,
    /// The author's values for its server variables.
    variables: BTreeMap<String, String>,
}
impl Source {
    fn new(prepared: PreparedSource, kind: &str, stated: bool) -> Self {
        let schemas = match (prepared.description(), prepared.error()) {
            _ if !stated => Err(
                "the source has no document in it, and nothing is fetched here. Put the document into the source"
                    .to_owned(),
            ),
            (Some(document), _) => Ok(Schemas::new(value(&document.root()))),
            (None, Some(why)) => Err(format!("the source cannot be read: {why}")),
            (None, None) => Err("the source cannot be read".to_owned()),
        };
        Self {
            prepared,
            schemas,
            edition: match kind {
                KIND_32 => Edition::V32,
                _ => Edition::V31,
            },
            variables: BTreeMap::new(),
        }
    }
}

struct Selected {
    operation: String,
    key: String,
    source: String,
    plan: Plan,
}

impl Mounts {
    /// Mount selected OpenAPI 3.1 or 3.2 bindings without generating a description. Each is a
    /// binding's key or a [`Mount`]. A missing inverse or ambiguous route rejects the set
    /// before it can be used, with every reason that was found.
    pub fn new<M: Into<Mount>>(
        document: &ConformantDocument,
        bindings: impl IntoIterator<Item = M>,
    ) -> Result<Self, Vec<Unfit>> {
        let mut errors = Vec::new();
        let mut selected = Vec::new();
        let mut sources = BTreeMap::new();
        let whole = serde_json::from_str(&document.value().text());
        let mut own = Schemas::new(whole.unwrap_or(Value::Null));
        for mount in bindings {
            let mount = mount.into();
            match select(document, &mount, &mut sources, &mut own) {
                Ok(one) => selected.push(one),
                Err(why) => errors.extend(why),
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let places = selected.iter();
        let mut routes = Exposures::new(
            document,
            places.map(|one| (one.operation.as_str(), one.plan.place.clone())),
            &[],
        )?;
        for (route, one) in routes.all.iter_mut().zip(&selected) {
            route.keys.clone_from(&one.plan.keys);
            let others = [
                (At::Cookie, &one.plan.cookies),
                (At::Header, &one.plan.headers),
            ];
            let others = others.into_iter();
            route.other_keys = others
                .flat_map(|(at, keys)| keys.iter().map(move |key| (at, key.clone())))
                .collect();
            route.binding.clone_from(&one.key);
            route.body_required |= one.plan.body_required;
            route.void |= one.plan.answers.value.is_none();
            route.full |= one.plan.answers.empty.is_none();
            route.reasons.clone_from(&one.plan.reasons);
        }
        let (mut errors, mut open) = (Vec::new(), BTreeSet::new());
        for (route, one) in routes.all.iter().zip(&selected) {
            // A single member of the body has its note from the plan.
            // One of QUERY is never left out, whatever the source says.
            let open_body = route.body_required && !one.plan.body_required;
            if route.body == Body::Rest && open_body && *route.method() != QUERY {
                let shape = one.plan.place.shape.iter();
                let names = shape.flat_map(|it| {
                    it.required.iter().filter(move |name| {
                        !it.made.contains(name)
                            && !route.slots.iter().any(|slot| slot.member == **name)
                    })
                });
                let names: Vec<_> = names.map(String::as_str).collect();
                let needs = match names.is_empty() {
                    true => "a member in it".to_owned(),
                    false => names.join(" and "),
                };
                open.insert(format!(
                    "{}: the source lets callers leave out the body. The operation needs {needs}, so such a request is refused",
                    one.operation
                ));
            }
            for unfilled in &one.plan.absent {
                let at = match unfilled.spot {
                    Spot::Query => At::Query,
                    Spot::Cookie => At::Cookie,
                    _ => continue,
                };
                for slot in route
                    .slots
                    .iter()
                    .filter(|it| it.at == at && !it.codec.whole)
                {
                    let names = unfilled.crossing(slot);
                    if names.is_empty() {
                        continue;
                    }
                    let mut made = one.plan.back.made.iter();
                    let constant =
                        made.any(|it| it.member == slot.member && matches!(it.must, Must::Be(_)));
                    let read = match constant {
                        true => "is not refused where it has the binding's constant, and no member says so".to_owned(),
                        false => format!("is read as {}, and is not refused", slot.member),
                    };
                    open.insert(format!(
                        "{}: {} in the {} can come from a caller who means the parameter {}, which the binding does not fill. That {read}",
                        one.operation, names.join(" or "), at.name(), unfilled.name
                    ));
                }
            }
            for (at, keys) in [(At::Query, &one.plan.keys), (At::Cookie, &one.plan.cookies)] {
                for found in logins::beside(&route.slots, at, keys) {
                    match found {
                        Ok(note) => {
                            open.insert(format!("{}: {note}", one.operation));
                        }
                        Err(why) => errors.push(Unfit::new(&one.operation, Limit::Mapping, why)),
                    }
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        // A concrete path wins inside its own description. Callers of a
        // different source cannot be expected to know those exceptions.
        for (at, one) in routes.all.iter().enumerate() {
            for (before, other) in routes.all[..at].iter().enumerate() {
                if selected[at].source != selected[before].source
                    && let Some(why) = dispute(&Side::of(one, ""), &Side::of(other, ""), false)
                {
                    return Err(vec![Unfit::all(Limit::Mapping, why)]);
                }
            }
        }
        let (reserved, mut notes) = beside(&routes, &selected, &sources)?;
        notes.extend(open);
        let (mut kept, mut questions) = (BTreeMap::new(), BTreeMap::<_, Vec<_>>::new());
        for (one, reserved) in selected.into_iter().zip(reserved) {
            let plan = one.plan;
            let named = plan.notes.iter();
            notes.extend(named.map(|note| format!("{}: {note}", one.operation)));
            questions
                .entry(one.source)
                .or_default()
                .extend(plan.questions);
            kept.insert(
                one.key,
                Kept {
                    reserved,
                    answers: plan.answers,
                    back: plan.back,
                    absent: plan.absent,
                    needed: plan.needed,
                    cookies: plan.cookies,
                    security: plan.security,
                },
            );
        }
        for (source, questions) in questions {
            if let Ok(schemas) = &sources[&source].schemas {
                notes.extend(judge(&questions, schemas, &own));
            }
        }
        notes.extend_from_slice(routes.notes());
        Ok(Self {
            routes,
            kept,
            notes,
        })
    }
    /// What callers cannot send here, what the source leaves open, and where the source and
    /// the operation differ. None of it is wrong by itself. A note names no value of a
    /// request.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }
    /// The binding for a request. `path` is what follows the mount point, as it was sent.
    /// [`Found::Method`] lists the methods of mounted bindings only, though the source can
    /// have more at this path: a 405 names what this host supports now (RFC 9110 §15.5.6).
    /// A request that the source gives to a path without a mount reaches no operation here. It
    /// finds nothing, or the other methods that are mounted there.
    pub fn find<'a>(&'a self, method: &Method, path: &'a str) -> Found<Mounted<'a>> {
        // A concrete sibling with this method takes precedence (OA31-092). Another
        // template accepting these same bytes and method is ambiguous even
        // if the host elected to mount just one of the public operations.
        let serves = |route: &Exposed| {
            let mut reserved = self.kept[route.binding()].reserved.iter();
            !reserved.any(|it| fits(it, path).is_some())
        };
        match self.routes.find_among(method, path, serves) {
            Found::One(route) => Found::One(Mounted {
                matched: path,
                route,
                kept: &self.kept[route.binding()],
            }),
            Found::Method(methods) => Found::Method(methods),
            Found::Nothing => Found::Nothing,
        }
    }
    /// The addresses as plain data, as [`Exposures::targets`] gives them. What the
    /// source gives to a path without a mount is in [`Target::reserved`].
    pub fn targets(&self, mount: &str, owner: &str) -> Vec<Target> {
        let mut all = self.routes.targets(mount, owner);
        for (target, route) in all.iter_mut().zip(self.routes.iter()) {
            let reserved = self.kept[route.binding()].reserved.iter();
            target.reserved = reserved.map(|path| format!("{mount}{path}")).collect();
        }
        all
    }
    pub(crate) fn routes(&self) -> &Exposures {
        &self.routes
    }
}

/// Reads one binding with its source.
fn select(
    document: &ConformantDocument,
    mount: &Mount,
    sources: &mut BTreeMap<String, Source>,
    own: &mut Schemas,
) -> Result<Selected, Vec<Unfit>> {
    let key = &*mount.key;
    let cancel = CancellationToken::new();
    let Some(binding) = document.binding(key) else {
        let why = format!("no binding named {key}");
        return Err(vec![Unfit::all(Limit::Mapping, why)]);
    };
    let operation = binding.operation_key().into_owned();
    let no = |limit, why: String| Err(vec![Unfit::new(&operation, limit, why)]);
    let source = binding.source();
    let kind = source.kind().into_owned();
    if !matches!(&*kind, KIND_31 | KIND_32) {
        let why = "expected an OpenAPI 3.1 or 3.2 source";
        return no(Limit::Package, why.into());
    }
    let name = binding.source_key().into_owned();
    let entry = sources.entry(name.clone());
    let read = entry.or_insert_with(|| {
        let data = source.value().get("data");
        let stated = data.is_some_and(|it| it.get("document").is_some());
        let prepared = OpenApi::default().prepare_source(source, &cancel);
        Source::new(prepared, &kind, stated)
    });
    for (variable, value) in &mount.variables {
        let before = read.variables.insert(variable.clone(), value.clone());
        if before.is_some_and(|before| before != *value) {
            let why = format!("the server variable {variable} has two values for one source");
            return no(Limit::Mapping, why);
        }
    }
    let schemas = match &mut read.schemas {
        Ok(schemas) => schemas,
        Err(why) => {
            let why = why.clone();
            return no(Limit::Package, why);
        }
    };
    let prepared = &read.prepared;
    let line = prepared.request_line(key);
    let target = line.as_ref().and_then(|line| {
        let method = inspect::Method::from_token(&line.method).ok()?;
        prepared.description()?.operation(&line.path, method).ok()
    });
    let (Some(line), Some(target), Some(data)) = (line, target, binding.data()) else {
        let why = match prepared.preflight_details(key, &cancel) {
            Ok(Preflight::Refused(why)) => why.to_string(),
            _ => "the source has no such operation".into(),
        };
        let why = format!("the binding's target cannot be read: {why}");
        return no(Limit::Package, why);
    };
    let described = match target.describe_for_security_selection(&Cancellation::default()) {
        Ok((described, _)) => described,
        Err(why) => {
            let why = format!("the source's operation cannot be read: {why}");
            return no(Limit::Package, why);
        }
    };
    let asked = Asked {
        document,
        mount,
        operation: &operation,
        data: data.view(),
        method: &line.method,
        path: &line.path,
        edition: read.edition,
        described: &described,
        target: &value(&target.value()),
    };
    let plan = plan(&asked, schemas, own);
    let mut plan = plan.map_err(|why| {
        let all = why.into_iter();
        all.map(|(limit, why)| Unfit::new(&operation, limit, why))
            .collect::<Vec<_>>()
    })?;
    if let Ok(Preflight::Refused(why)) = prepared.preflight_details(key, &cancel) {
        plan.notes.push(format!(
            "the adapter openbindings-openapi refuses every call of this binding before it is sent ({why}). Another client can still send such a request"
        ));
    }
    Ok(Selected {
        operation,
        key: key.to_owned(),
        source: name,
        plan,
    })
}

/// The reserved paths of each route, and the notes.
type Beside = (Vec<Vec<String>>, Vec<String>);

/// For each route the paths of all mounted sources that some request for it can also mean, and
/// what the author should know of them.
fn beside(
    routes: &Exposures,
    selected: &[Selected],
    sources: &BTreeMap<String, Source>,
) -> Result<Beside, Vec<Unfit>> {
    let mut notes = BTreeSet::new();
    let mut paths = BTreeMap::new();
    for (name, source) in sources {
        let Ok(schemas) = &source.schemas else {
            continue;
        };
        let all = routes::siblings(&schemas.root, &source.variables);
        for (variable, value) in &source.variables {
            let mut declared = all
                .iter()
                .flat_map(routes::Sibling::all_servers)
                .filter_map(|it| it.variables.get(variable))
                .peekable();
            let why = if declared.peek().is_none() {
                "no server of the source has it"
            } else if declared.any(|it| {
                let listed = it.get("enum").and_then(Value::as_array);
                listed.is_some_and(|all| !all.iter().any(|one| one == value))
            }) {
                "the source lists the values that it can have, and this is none of them"
            } else {
                continue;
            };
            let why = format!("the server variable {variable}: {why}");
            return Err(vec![Unfit::all(Limit::Mapping, why)]);
        }
        paths.insert(name, all);
    }
    let mut reserved = Vec::new();
    for (route, one) in routes.all.iter().zip(selected) {
        let method = route.method().as_str();
        let own = paths[&one.source].iter();
        let Some(base) = own.clone().find(|it| it.key == route.paths_key()) else {
            let why = "the source has no such path";
            return Err(vec![Unfit::new(&one.operation, Limit::Package, why)]);
        };
        let base = base.servers(method);
        for (name, value) in &base.defaults {
            notes.insert(format!(
                "the server variable {name} is taken at its default {value}. State another value with Mount::server_variable"
            ));
        }
        let mut all = Vec::new();
        for (name, siblings) in &paths {
            let same = **name == one.source;
            let (found, said) = routes::around(route, method, base, siblings, same)
                .map_err(|why| vec![Unfit::new(&one.operation, Limit::Mapping, why)])?;
            all.extend(found);
            notes.extend(said.iter().map(|note| format!("{}: {note}", one.operation)));
        }
        reserved.push(all);
    }
    Ok((reserved, notes.into_iter().collect()))
}
