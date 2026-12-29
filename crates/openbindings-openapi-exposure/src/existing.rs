//! Reading a chosen set of public bindings never edits or regenerates their source.
use crate::{
    Exposed, Exposures, Found, Limit, Place, Refused, Representation, Undeclared, Unfit,
    place::Body,
    targets::{Side, dispute},
    text::{decoded, fields, fits},
};
use dynamic_openapi_client::inspect::MediaType;
use http::{Method, Response, request::Parts};
use openbindings::{ConformantDocument, JsonLimits, JsonRef, JsonValue};
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{KIND_31, KIND_32, OpenApi};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Existing routes at a host-selected mount. Hosts still authorize each request,
/// enforce its schema and choose how to fulfill declared failures.
pub struct Mounts {
    routes: Exposures,
    reserved: BTreeMap<String, Vec<String>>,
    answers: BTreeMap<String, Answers>,
}
#[derive(Default)]
struct Answers {
    value: Option<u16>,
    empty: Option<u16>,
}
/// A route in an existing description. No credentials or server are selected here.
pub struct Mounted<'a> {
    route: &'a Exposed,
    matched: &'a str,
    answers: &'a Answers,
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
    /// Decode the request at the matched path relative to the mount point.
    pub fn decode(
        &self,
        request: &Parts,
        path: &str,
        body: &[u8],
        limits: JsonLimits,
    ) -> Result<Option<JsonValue>, Refused> {
        if request.method != *self.route.method() {
            return Err(Refused {
                at: crate::At::Path,
                status: http::StatusCode::METHOD_NOT_ALLOWED,
                message: "the method does not match the selected binding".into(),
            });
        }
        if self.matched != path || !request.uri.path().ends_with(path) {
            return Err(Refused {
                at: crate::At::Path,
                status: http::StatusCode::BAD_REQUEST,
                message: "the request path changed after route selection".into(),
            });
        }
        self.route.decode(request, path, body, limits)
    }
    /// Do not supply a default success code when the description lacks one.
    pub fn answer(&self, value: Option<&JsonValue>) -> Result<Response<Vec<u8>>, Undeclared> {
        let status = if value.is_some() {
            self.answers.value
        } else {
            self.answers.empty
        };
        if status.is_none() {
            return Err(Undeclared(
                "the binding declares no success for this result".into(),
            ));
        }
        self.route.answer(value)
    }
}
impl Mounts {
    /// Mount selected OpenAPI 3.1 or 3.2 bindings without generating a description.
    /// A missing inverse or ambiguous route rejects the set before it can be used.
    pub fn new<'a>(
        document: &ConformantDocument,
        bindings: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, Vec<Unfit>> {
        let mut plans = Vec::new();
        let mut answers = BTreeMap::new();
        let mut errors = Vec::new();
        let api = OpenApi::default();
        let cancel = CancellationToken::new();
        let mut sources = BTreeMap::new();
        let mut owners = BTreeMap::new();
        for key in bindings {
            let Some(binding) = document.binding(key) else {
                errors.push(Unfit::all(
                    Limit::Mapping,
                    format!("no binding named {key}"),
                ));
                continue;
            };
            let op = binding.operation_key().into_owned();
            let source = binding.source();
            if !matches!(source.kind().as_ref(), KIND_31 | KIND_32) {
                errors.push(Unfit::new(
                    &op,
                    Limit::Package,
                    "expected an OpenAPI 3.1 or 3.2 source",
                ));
                continue;
            }
            let (read, raw) = sources
                .entry(binding.source_key().into_owned())
                .or_insert_with(|| {
                    let raw = source
                        .value()
                        .get("data")
                        .and_then(|v| v.get("document"))
                        .and_then(|v| serde_json::from_str::<Value>(&v.text()).ok());
                    (api.prepare_source(source, &cancel), raw)
                });
            let data = binding
                .data()
                .and_then(|v| serde_json::from_str::<Value>(&v.text()).ok());
            let (Some(line), Some(raw), Some(data)) = (read.request_line(key), raw.as_ref(), data)
            else {
                errors.push(Unfit::new(
                    &op,
                    Limit::Package,
                    "cannot resolve the selected binding in its inline source",
                ));
                continue;
            };
            let Some(operation) = document
                .value()
                .get("operations")
                .and_then(|ops| ops.get(&op))
            else {
                errors.push(Unfit::new(
                    &op,
                    Limit::Mapping,
                    "cannot resolve the bound operation",
                ));
                continue;
            };
            match plan(raw, &data, &line.method, &line.path, operation) {
                Ok((place, reply, required, params)) => {
                    plans.push((op, key.to_owned(), place, required, params));
                    owners.insert(key.to_owned(), binding.source_key().into_owned());
                    answers.insert(key.to_owned(), reply);
                }
                Err(why) => errors.push(Unfit::new(&op, Limit::Package, why)),
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut routes = Exposures::new(
            document,
            plans
                .iter()
                .map(|(op, _, place, _, _)| (op.as_str(), place.clone())),
            &[],
        )?;
        for (route, (_, key, _, required, params)) in routes.all.iter_mut().zip(plans) {
            params.verify(route)?;
            route.binding = key;
            route.body_required |= required;
        }
        // A concrete path wins inside its own description. Callers of a
        // different source cannot be expected to know those exceptions.
        for (i, one) in routes.all.iter().enumerate() {
            for other in &routes.all[..i] {
                if owners[one.binding()] != owners[other.binding()]
                    && let Some(why) = dispute(&Side::of(one, ""), &Side::of(other, ""), false)
                {
                    return Err(vec![Unfit::all(Limit::Mapping, why)]);
                }
            }
        }
        let mut reserved = BTreeMap::new();
        for route in &routes.all {
            let method = route.method().as_str().to_ascii_lowercase();
            let mut siblings = Vec::new();
            let selected = sources
                .get(&owners[route.binding()])
                .and_then(|(_, raw)| raw.as_ref())
                .ok_or_else(|| vec![Unfit::all(Limit::Package, "missing selected source")])?;
            let chosen = resolved(selected, &selected["paths"][route.path()])
                .map_err(|reason| vec![Unfit::all(Limit::Mapping, reason)])?;
            let base = servers(selected, chosen, &method);
            for (source, (_, raw)) in &sources {
                let own = owners.get(route.binding()) == Some(source);
                let Some(api) = raw else {
                    return Err(vec![Unfit::all(Limit::Package, "missing path description")]);
                };
                for (path, item) in api["paths"].as_object().into_iter().flatten() {
                    if !path.starts_with('/') || (own && path == route.path()) {
                        continue;
                    }
                    let item =
                        resolved(api, item).map_err(|why| vec![Unfit::all(Limit::Mapping, why)])?;
                    let fixed = !path.contains('{');
                    let same_method = item.get(&method).is_some();
                    if !(same_method || own && fixed) {
                        continue;
                    }
                    let path = wire_path(path);
                    let other = servers(api, item, &method);
                    if same_method {
                        // Comparing relative keys alone can miss a collision at
                        // another server prefix. Hosts choose where to mount.
                        check_prefixes(base, route.path(), other, path)
                            .map_err(|reason| vec![Unfit::all(Limit::Mapping, reason)])?;
                    }
                    if own && !route.path().contains('{') && !fixed {
                        continue;
                    }
                    if path.contains('{') && fields(path).is_err() {
                        // In 3.2 a parameter name can contain a slash. Only
                        // compare complete literal segments before the first
                        // expression. Do not split a name into path segments.
                        let disjoint = route.path().split('/').zip(path.split('/'))
                            .take_while(|(_, part)| !part.contains('{'))
                            .any(|(a,b)| !a.contains('{') && matches!((decoded(a),decoded(b)), (Some(x), Some(y)) if x != y));
                        if disjoint {
                            continue;
                        }
                        return Err(vec![Unfit::all(
                            Limit::Mapping,
                            format!("cannot rule out overlap with {path}"),
                        )]);
                    }
                    if crate::text::common(route.path(), path).is_some() {
                        siblings.push(path.to_owned());
                    }
                }
            }
            reserved.insert(route.binding().to_owned(), siblings);
        }
        Ok(Self {
            routes,
            answers,
            reserved,
        })
    }
    /// Match only the chosen method and relative path.
    pub fn find<'a>(&'a self, method: &Method, path: &'a str) -> Option<Mounted<'a>> {
        let Found::One(route) = self.routes.find(method, path) else {
            return None;
        };
        // A concrete sibling takes precedence regardless of method. Another
        // template accepting these same bytes and method is ambiguous even
        // if the host elected to mount just one of the public operations.
        if self
            .reserved
            .get(route.binding())
            .is_some_and(|paths| paths.iter().any(|p| fits(p, path).is_some()))
        {
            return None;
        }
        Some(Mounted {
            matched: path,
            route,
            answers: self.answers.get(route.binding())?,
        })
    }
}
type Check<T> = Result<T, &'static str>;

// Delimiters in a parameter name and percent-encoded data are not
// delimiters of the request target.
fn wire_path(key: &str) -> &str {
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
fn servers<'a>(api: &'a Value, item: &'a Value, method: &str) -> Option<&'a Value> {
    // OA31-087. Empty operation and path lists inherit. Only the root
    // defaults to /, and a malformed list still needs to be rejected.
    [item.get(method), Some(item)]
        .into_iter()
        .flatten()
        .filter_map(|scope| scope.get("servers"))
        .find(|list| !list.as_array().is_some_and(Vec::is_empty))
        .or_else(|| api.get("servers"))
}
fn check_prefixes(a: Option<&Value>, one: &str, b: Option<&Value>, other: &str) -> Check<()> {
    fn prefixes(servers: Option<&Value>) -> Check<BTreeSet<String>> {
        let mut result = BTreeSet::new();
        if let Some(servers) = servers {
            for server in servers.as_array().ok_or("missing server list")? {
                let url = server["url"].as_str().ok_or("missing server URL")?;
                if url.contains(['{', '}', '?', '#']) {
                    return Err("resolve variable server addresses before comparing routes");
                }
                let uri = url
                    .parse::<http::Uri>()
                    .map_err(|_| "resolve the server URL before comparing routes")?;
                let prefix = uri.path().strip_suffix('/').unwrap_or(uri.path());
                if (!url.starts_with('/') && (uri.scheme().is_none() || uri.authority().is_none()))
                    || (!prefix.is_empty() && fields(prefix).is_err())
                {
                    return Err("resolve the public mount paths before comparing routes");
                }
                result.insert(prefix.to_owned());
            }
        }
        if result.is_empty() {
            result.insert(String::new());
        }
        Ok(result)
    }
    // Even identical lists can put two different relative paths at the
    // same address when callers select different servers. Equal prefixes
    // are already compared by the ordinary relative path rules.
    let left = prefixes(a)?;
    let right = prefixes(b)?;
    for base in &left {
        for alternate in &right {
            if base == alternate {
                continue;
            }
            let first = format!("{base}{one}");
            let second = format!("{alternate}{other}");
            if fields(&first).is_err()
                || fields(&second).is_err()
                || crate::text::common(&first, &second).is_some()
            {
                return Err("the server paths do not distinguish the public routes");
            }
        }
    }
    Ok(())
}

// Follow document references only. No URL retrieval, no schema evaluation,
// and never continue with a partially resolved parameter or operation.
fn resolved<'a>(api: &'a Value, mut v: &'a Value) -> Check<&'a Value> {
    let mut visited = BTreeSet::new();
    while let Some(reference) = v.get("$ref") {
        let r = reference.as_str().ok_or("invalid reference")?;
        if !visited.insert(r) {
            return Err("cyclic reference in the public route");
        }
        if v.as_object().is_some_and(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "$ref" | "summary" | "description"))
        }) {
            return Err("cannot merge siblings of a referenced route");
        }
        let pointer = r
            .strip_prefix('#')
            .and_then(decoded)
            .ok_or("resolve the external reference before mounting this route")?;
        v = api.pointer(&pointer).ok_or("unresolved route reference")?;
    }
    Ok(v)
}
// This reader serves one declared representation in each direction. Additional
// media choices would need negotiation, even when one caller picks a preference.
fn representation(
    v: &Value,
    request_media: Option<&Value>,
    operation_schema: Option<JsonRef<'_>>,
) -> Check<Representation> {
    let content = v
        .get("content")
        .and_then(Value::as_object)
        .ok_or("missing representation")?;
    if content.len() != 1 {
        return Err("the selected representation needs a different reader or negotiation");
    }
    let (name, entry) = content.iter().next().expect("one representation");
    let declared = MediaType::parse(name).ok_or("invalid declared media type")?;
    if let Some(choice) = request_media
        && choice.as_str().and_then(MediaType::parse).as_ref() != Some(&declared)
    {
        return Err("the binding and the declared media type disagree");
    }
    if name == "application/json" {
        return Ok(Representation::Json);
    }
    let fields = entry.as_object().ok_or("missing media type object")?;
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "schema" | "example" | "examples") && !k.starts_with("x-"))
    {
        return Err("the media type object needs a different mapping");
    }
    if Representation::Text.accepts(&declared) {
        // Never equate different constraints just because both values are strings.
        let schema = operation_schema
            .and_then(|s| serde_json::from_str::<Value>(&s.text()).ok())
            .ok_or("a text value needs a string schema")?;
        if let Some(public) = fields.get("schema") {
            if *public != schema {
                return Err("the operation and text schemas need a common mapping");
            }
        } else if schema != serde_json::json!({"type":"string"}) {
            return Err("the text body does not declare the operation's constraints");
        }
        return Ok(Representation::Text);
    }
    if Representation::Binary.accepts(&declared) && !fields.contains_key("schema") {
        // Exposures::new checks the operation's Base64 schema. The raw wire
        // representation does not carry an encoded JSON string.
        return Ok(Representation::Binary);
    }
    Err("the selected representation needs a different reader or negotiation")
}
// Each supported response has one concrete key matching what answer() emits.
// OA31-105 permits extra parameters there. OA31-117 requires the actual answer
// to carry every selected parameter apart from a JSON charset.
fn admits_response(choice: &Value, media: Representation) -> bool {
    let Some(selected) = choice
        .as_str()
        .filter(|s| !s.contains('*'))
        .and_then(|s| MediaType::parse(s.trim_matches([' ', '\t'])))
    else {
        return false;
    };
    let emitted = MediaType::parse(media.media()).expect("fixed response media type");
    selected.essence() == emitted.essence()
        && !selected.repeats_a_parameter()
        && selected.parameters().all(|(name, value)| {
            emitted.is_json() && name == "charset" || emitted.parameter(name) == Some(value)
        })
}
fn replies(
    api: &Value,
    op: &Value,
    selected: Option<&Value>,
    output: Option<JsonRef<'_>>,
) -> Check<(Answers, Representation)> {
    let mut result = Answers::default();
    let mut media = Representation::Json;
    for (key, declared) in op["responses"]
        .as_object()
        .ok_or("missing response declarations")?
    {
        if !key.starts_with('2') {
            continue;
        }
        let code = key
            .parse::<u16>()
            .map_err(|_| "choose a concrete status for the success range")?;
        let response = resolved(api, declared)?;
        if response.get("headers").is_some() {
            return Err("response headers need a host mapping");
        }
        let slot = if response.get("content").is_some() {
            media = representation(response, None, output)?;
            if selected.is_some_and(|choice| !admits_response(choice, media)) {
                return Err("the answer cannot satisfy the selected response media type");
            }
            &mut result.value
        } else {
            &mut result.empty
        };
        if slot.replace(code).is_some() {
            return Err("choose which success to use for this result");
        }
    }
    if result.value.is_none() && result.empty.is_none() {
        return Err("no concrete success response");
    }
    if result.value.is_none() && selected.is_some() {
        return Err("the binding selects media for an undeclared response body");
    }
    Ok((result, media))
}
fn plan(
    api: &Value,
    data: &Value,
    method: &str,
    path: &str,
    operation: JsonRef<'_>,
) -> Check<(Place, Answers, bool, Parameters)> {
    let fields = data.as_object().ok_or("missing binding data")?;
    for key in fields.keys() {
        match key.as_str() {
            "input" | "path" | "method" | "media" | "responseMedia" => (),
            _ => {
                return Err(
                    "this binding needs a mapping for its remaining request or response choices",
                );
            }
        }
    }
    let item = resolved(api, &api["paths"][path])?;
    let op = item
        .get(method.to_ascii_lowercase())
        .ok_or("missing selected operation")?;
    let (answers, response) = replies(api, op, data.get("responseMedia"), operation.get("output"))?;
    let mut place = Place::at(method, path).respond_as(response);
    if let Some(code) = answers.value {
        place = place.success(code)
    }
    if let Some(code) = answers.empty {
        place = place.empty(code)
    }
    if answers.value.is_none() && answers.empty == Some(200) {
        place = place.success(201)
    }
    let body = op
        .get("requestBody")
        .map(|b| resolved(api, b))
        .transpose()?;
    if let Some(b) = body {
        place = place.request_as(representation(
            b,
            data.get("media"),
            operation.get("input"),
        )?);
    } else if data.get("media").is_some() {
        return Err("the binding selects media for an undeclared request body");
    }
    let required = body.is_some_and(|b| b["required"] == true);
    let mapping = &data["input"];
    if mapping == r#"{"body": $}"#
        && body.is_some()
        && op.get("parameters").is_none()
        && item.get("parameters").is_none()
    {
        place.body = Some(Body::Whole);
        return Ok((place, answers, required, Parameters::default()));
    }
    let map = mapping
        .as_object()
        .ok_or("provide the inverse of the selected input transform")?;
    if map
        .keys()
        .any(|k| !matches!(k.as_str(), "query" | "header" | "path" | "body"))
    {
        return Err("unsupported binding input location");
    }
    place.body = Some(match (body, map.get("body").and_then(Value::as_str)) {
        (Some(_), Some("*")) => Body::Rest,
        (Some(_), Some(name)) => Body::Member(name.into()),
        (None, None) if !map.contains_key("body") => Body::Nothing,
        _ => return Err("the request body needs an explicit inverse"),
    });
    let params = parameters(api, item, op, mapping, &mut place)?;
    Ok((place, answers, required, params))
}
#[derive(Default)]
struct Parameters(BTreeMap<(String, String), Parameter>);
struct Parameter {
    ty: String,
    list: bool,
    required: bool,
    pipe_delimited: bool,
}
fn identity(location: &str, name: &str) -> (String, String) {
    let key = if location == "header" {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    };
    (location.to_owned(), key)
}

// A sender can omit even a required parameter and let an elected API key
// supply it. The request no longer distinguishes the two original inputs.
fn distinguish_keys(api: &Value, op: &Value, slots: &Parameters) -> Check<()> {
    let Some(security) = op.get("security").or_else(|| api.get("security")) else {
        return Ok(());
    };
    let mapped: BTreeSet<_> = slots
        .0
        .keys()
        .filter(|(at, _)| matches!(at.as_str(), "query" | "header"))
        .map(|(at, name)| identity(at, name))
        .collect();
    if mapped.is_empty() {
        return Ok(());
    }
    let schemes = &api["components"]["securitySchemes"];
    let uri_keys = api["openapi"]
        .as_str()
        .is_some_and(|v| v.starts_with("3.2."));
    for alternative in security.as_array().ok_or("invalid security requirements")? {
        let required = alternative
            .as_object()
            .ok_or("invalid security requirement")?;
        // A 3.1 alternative with an unknown scheme cannot be elected.
        if !uri_keys && required.keys().any(|key| schemes.get(key).is_none()) {
            continue;
        }
        for key in required.keys() {
            let raw = if let Some(scheme) = schemes.get(key) {
                scheme
            } else {
                let pointer = key
                    .strip_prefix('#')
                    .and_then(decoded)
                    .ok_or("resolve the external security scheme before mounting this route")?;
                api.pointer(&pointer).ok_or("unresolved security scheme")?
            };
            let scheme = resolved(api, raw)?;
            if scheme["type"] != "apiKey" {
                continue;
            }
            let at = scheme["in"].as_str().ok_or("missing API key location")?;
            let name = scheme["name"].as_str().ok_or("missing API key name")?;
            // OA31-072 joins cookie pairs to the same field, after any
            // value supplied by the header parameter itself.
            if at == "cookie" && mapped.contains(&identity("header", "Cookie")) {
                return Err(
                    "a cookie API key can add a pair to the mapped Cookie header, so the original input is ambiguous",
                );
            }
            if mapped.contains(&identity(at, name)) {
                return Err(
                    "an API key can also supply a mapped parameter, so the original input is ambiguous",
                );
            }
        }
    }
    Ok(())
}

fn parameters(
    api: &Value,
    item: &Value,
    op: &Value,
    mapping: &Value,
    place: &mut Place,
) -> Check<Parameters> {
    let mut effective = BTreeMap::new();
    for scope in [item, op] {
        let Some(params) = scope.get("parameters") else {
            continue;
        };
        let mut local = BTreeSet::new();
        for raw in params.as_array().ok_or("invalid parameter array")? {
            let param = resolved(api, raw)?;
            let name = param["name"].as_str().ok_or("missing parameter name")?;
            let location = param["in"].as_str().ok_or("missing parameter location")?;
            if !local.insert(identity(location, name)) {
                return Err("duplicate parameter at one level");
            }
            effective.insert(identity(location, name), param);
        }
    }
    let mut slots = Parameters::default();
    for location in ["path", "query", "header"] {
        let Some(entries) = mapping.get(location) else {
            continue;
        };
        for (name, selector) in entries.as_object().ok_or("invalid input map")? {
            let member = selector
                .as_str()
                .ok_or("a fixed input needs an explicit inverse")?;
            let p = effective
                .remove(&identity(location, name))
                .ok_or("a mapped parameter is absent from this operation")?;
            let default = if location == "query" {
                "form"
            } else {
                "simple"
            };
            let schema = &p["schema"];
            if location == "path"
                && let Some(negative) = schema.get("not")
            {
                let excluded = negative
                    .get("enum")
                    .and_then(Value::as_array)
                    .filter(|_| negative.as_object().is_some_and(|obj| obj.len() == 1))
                    .ok_or("the path exclusion needs an explicit inverse")?;
                let texts = excluded
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()
                    .ok_or("the excluded path values must be strings")?;
                place.except.push((
                    member.to_owned(),
                    texts.into_iter().map(str::to_owned).collect(),
                ));
            }
            let array = schema["type"] == "array";
            let schema = if array { &schema["items"] } else { schema };
            let ty = schema["type"]
                .as_str()
                .ok_or("a parameter needs a known scalar representation")?;
            let pipe_delimited = p["style"] == "pipeDelimited";
            let supported = if pipe_delimited {
                location == "query" && array && p.get("explode").is_none_or(|v| v == false)
            } else {
                p.get("style").is_none_or(|v| v == default)
                    && (!array || (location == "query" && p["explode"] != false))
            };
            if !supported
                || p.get("content").is_some()
                || p["allowReserved"] == true
                || p["allowEmptyValue"] == true
            {
                return Err("the parameter needs another serialization style");
            }
            slots.0.insert(
                (location.to_owned(), name.clone()),
                Parameter {
                    ty: ty.into(),
                    list: array,
                    required: p["required"] == true,
                    pipe_delimited,
                },
            );
            let pair = (name.clone(), member.to_owned());
            match location {
                "path" => place.path_members.push(pair),
                "query" => place.query.push(pair),
                _ => place.header.push(pair),
            }
        }
    }
    if !effective.is_empty() {
        return Err("the binding does not say where to put every declared parameter");
    }
    let path_fields = fields(&place.path).map_err(|_| "unsupported path template")?;
    if path_fields.len() != place.path_members.len()
        || path_fields
            .iter()
            .any(|f| !place.path_members.iter().any(|(k, _)| k == f))
    {
        return Err("the path has unmapped fields");
    }
    distinguish_keys(api, op, &slots)?;
    Ok(slots)
}
impl Parameters {
    fn verify(&self, route: &mut Exposed) -> Result<(), Vec<Unfit>> {
        for slot in &mut route.slots {
            let wire = (slot.at.name().to_owned(), slot.wire.clone());
            let Some(parameter) = self.0.get(&wire) else {
                return Err(vec![Unfit::new(
                    &route.key,
                    Limit::Package,
                    "an inferred parameter has no declaration",
                )]);
            };
            if parameter.ty != slot.scalar.name() || parameter.list != slot.list {
                return Err(vec![Unfit::new(
                    &route.key,
                    Limit::Mapping,
                    "the parameter and its input member need different representations",
                )]);
            }
            if parameter.required != slot.required {
                return Err(vec![Unfit::new(
                    &route.key,
                    Limit::Mapping,
                    "the parameter and its input member disagree on requiredness",
                )]);
            }
            slot.pipe_delimited = parameter.pipe_delimited;
        }
        Ok(())
    }
}
