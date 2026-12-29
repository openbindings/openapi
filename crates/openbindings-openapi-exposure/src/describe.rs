//! What a caller is told: the operations at their addresses, as an OBI whose source is an
//! OpenAPI document.
use crate::{
    Exposed, Exposures, Limit, Representation, Unfit,
    exposed::{Slot, refusals},
    place::{Body, Stream},
    request::{At, REASON},
    schemas::{Schemas, exact, token, untoken},
    shape::keywords,
    text::object,
};
use http::StatusCode;
use openbindings::{ConformantDocument, Document, JsonRef};
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{DirectLoopback, KIND_31, KIND_32, OpenApi, Options, Preflight};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// What only the host knows of where its addresses stand. All of it is published.
#[derive(Clone, Debug, Default)]
pub struct Address {
    /// An absolute URL, with whatever the host puts before each path.
    pub server: String,
    /// An OpenAPI Security Scheme Object under a name. It is described, and never checked.
    pub sign_in: Option<(String, Value)>,
    /// Generation alone: the application reads its requests itself. It then states every
    /// refusal of its own with [`crate::Place::fails`], and keeps every exception itself.
    pub own_reading: bool,
}

/// Which OpenAPI edition to write for a new public description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Edition {
    /// OpenAPI 3.1. Per-record schemas stay in the OBI.
    V31,
    /// OpenAPI 3.2. Each record or event can have an `itemSchema`.
    V32,
}

/// An OBI for callers, and the OpenAPI document inside it.
#[derive(Clone, Debug)]
pub struct Described {
    /// The operations with these addresses only, and no other source or binding. The kind of
    /// its source is [`openbindings_openapi::KIND_32`] or [`openbindings_openapi::KIND_31`].
    pub document: ConformantDocument,
    /// The document of its one source.
    pub openapi: Value,
    /// Everything in [`Exposures::notes`], what the OpenAPI document cannot repeat, and each address
    /// with a described sign-in and no failure that covers 401.
    pub notes: Vec<String>,
}

const SOURCE: &str = "http";
const HOME: &str = "#/components/schemas/";
/// What an operation says to its callers. Extensions may be the supplier's own.
const TOLD: [&str; 7] = [
    "description",
    "deprecated",
    "tags",
    "aliases",
    "input",
    "output",
    "examples",
];

impl Exposures {
    /// Generate a new OpenAPI 3.2 description. Use [`Self::describe_for`] to choose the edition.
    pub fn describe(&self, at: &Address) -> Result<Described, Vec<Unfit>> {
        self.describe_for(at, Edition::V32)
    }

    /// Generate a new description in the requested edition and an OBI with these operations only.
    /// Sources, bindings, dependencies, extensions and unused schemas of the supplier stay behind.
    /// The requested kind's own reader has read the result before it is returned.
    pub fn describe_for(&self, at: &Address, edition: Edition) -> Result<Described, Vec<Unfit>> {
        let one = |why: Unfit| vec![why];
        at.check(&self.all).map_err(one)?;
        let package = |why: String| one(Unfit::all(Limit::Package, why));
        let schemas = Schemas::read(&self.document).map_err(package)?;
        let moved = schemas
            .moved(self.document.document(), HOME)
            .map_err(package)?;
        let mut writer = Writer {
            document: &self.document,
            schemas,
            moved,
            edition,
            at,
            notes: self.notes().to_vec(),
            components: BTreeSet::new(),
        };

        let (mut paths, mut bindings) = (json!({}), json!({}));
        for one in &self.all {
            let method = one.method.as_str().to_lowercase();
            paths[one.path()][&method] = writer.operation(one);
            // The status that tells a caller that its sign-in is missing or wrong (RFC 9110).
            if at.sign_in.is_some() && !one.declares(StatusCode::UNAUTHORIZED) {
                writer.notes.push(format!(
                    "{}: a sign-in is described, and no failure with status 401 at {} {}. `failure` refuses that status until `Place::fails` states it",
                    one.key, one.method, one.path()
                ));
            }
            let mut binding =
                json!({"operation": one.key, "source": SOURCE, "data": one.data(edition)});
            // The author's order: the first address, then the next.
            let same = self.all.iter().filter(|other| other.key == one.key);
            let place = same.clone().position(|other| other.binding == one.binding);
            if same.count() > 1 {
                binding["preference"] = json!(-(place.expect("one of them") as i64));
            }
            bindings[&one.binding] = binding;
        }
        let openapi = writer.openapi(paths).map_err(one)?;
        let mut parts = writer.parts(&self.all).map_err(one)?;
        let kind = match edition {
            Edition::V31 => KIND_31,
            Edition::V32 => KIND_32,
        };
        let sources = json!({SOURCE: {"kind": kind, "data": {"document": openapi}}});
        parts.push(("sources".into(), sources.to_string()));
        parts.push(("bindings".into(), bindings.to_string()));
        let made = openbindings::validate_document(object(&parts))
            .map_err(|why| package(why.to_string()))?;
        let findings = made
            .report()
            .findings
            .iter()
            .map(|it| Unfit::all(Limit::Package, it.message.clone()))
            .collect();
        let document = made.conformant().ok_or::<Vec<_>>(findings)?;
        read_back(&document, &self.all)?;
        Ok(Described {
            document,
            openapi,
            notes: writer.notes,
        })
    }
}

/// The reader that callers use has the last word. It sends nothing.
fn read_back(document: &ConformantDocument, all: &[Exposed]) -> Result<(), Vec<Unfit>> {
    let control = CancellationToken::new();
    let kind = |why: String| vec![Unfit::all(Limit::Kind, why)];
    let mut options = Options::default();
    // Whether nothing lies between is the caller's to know.
    options.direct_loopback = DirectLoopback::Every;
    let reader = OpenApi::new(options).map_err(|why| kind(why.to_string()))?;
    let read = reader.prepare_source(document.source(SOURCE).expect("made above"), &control);
    if let Some(why) = read.error() {
        return Err(kind(format!("callers cannot read the description: {why}")));
    }
    let refused = |one: &Exposed| match read.preflight_details(&one.binding, &control) {
        Ok(Preflight::Refused(why)) => {
            let why = format!(
                "callers cannot use the description: {}: {}",
                why.code(),
                why.message().unwrap_or_default()
            );
            Some(Unfit::new(&one.key, Limit::Kind, why))
        }
        _ => None,
    };
    let refused: Vec<_> = all.iter().filter_map(refused).collect();
    if refused.is_empty() {
        Ok(())
    } else {
        Err(refused)
    }
}

impl Address {
    fn check(&self, all: &[Exposed]) -> Result<(), Unfit> {
        let mapping = |why: String| Err(Unfit::all(Limit::Mapping, why));
        let whole = |url: http::Uri| {
            matches!(url.scheme_str(), Some("http" | "https"))
                && url.authority().is_some_and(|it| !it.as_str().contains('@'))
                && url.query().is_none()
        };
        if !self.server.parse().is_ok_and(whole) {
            return mapping(
                "the server is an absolute http or https URL without a user, a password or a query"
                    .into(),
            );
        }
        let scheme = self.sign_in.as_ref().map(|(_, scheme)| scheme);
        let key = scheme.filter(|it| it["type"] == "apiKey");
        if key.is_some_and(|it| it["in"] != "header") {
            return Err(Unfit::all(
                Limit::Package,
                "a sign-in key stands in a header only",
            ));
        }
        let field = key.and_then(|it| it["name"].as_str()).unwrap_or_default();
        let mut slots = all
            .iter()
            .flat_map(|one| &one.slots)
            .filter(|slot| slot.at == At::Header);
        if slots.any(|slot| slot.wire.eq_ignore_ascii_case(field)) {
            return mapping(format!("the header field {field} has two uses"));
        }
        Ok(())
    }
}

/// The input object, member by member, as the kind's binding data states it.
impl Exposed {
    fn data(&self, edition: Edition) -> Value {
        let mut data = json!({"path": self.path(), "method": self.method.as_str().to_lowercase()});
        let mut map = json!({});
        for Slot {
            at, wire, member, ..
        } in &self.slots
        {
            map[at.name()][wire] = member.clone().into();
        }
        match &self.body {
            Body::Whole => map = r#"{"body": $}"#.into(),
            Body::Rest => map["body"] = "*".into(),
            Body::Member(member) => map["body"] = member.clone().into(),
            Body::Nothing => {}
        }
        data["input"] = map;
        if self.place.request != Representation::Json {
            data["media"] = self.place.request.media().into();
        }
        if self.place.response != Representation::Json {
            data["responseMedia"] = self.place.response.media().into();
        }
        if let Some(stream) = self.place.stream {
            data["responseMedia"] = stream.media().into();
            if edition == Edition::V31 {
                data["responseRecords"] = true.into();
            }
            if stream == Stream::Events {
                data["output"] = "$json(data)".into(); // The value that each event has as text.
            }
        }
        if !self.place.outcomes.is_empty() {
            data["failure"] = self.place.outcomes.iter().map(u16::to_string).collect();
        }
        data
    }
}

struct Writer<'a> {
    document: &'a ConformantDocument,
    schemas: Schemas,
    /// The document with its references as they read inside an OpenAPI document.
    moved: Document,
    edition: Edition,
    at: &'a Address,
    notes: Vec<String>,
    components: BTreeSet<String>,
}

/// What a description with places repeats of an input object. `propertyNames` and
/// `additionalProperties` have nothing to say where no other member can come.
const REPEATED: [&str; 5] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "propertyNames",
];

impl Writer<'_> {
    /// A copy of a schema for the OpenAPI document, which also needs what it refers to.
    fn schema(&mut self, pointer: &str, what: &str) -> Option<Value> {
        self.document.value().at(pointer)?;
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
        let copy = self.schemas.portable(pointer).and_then(|used| {
            if let Some(name) = used.iter().find(|name| !name.bytes().all(plain)) {
                return Err(format!("OpenAPI allows no component named {name}"));
            }
            let copy = exact(&self.moved, pointer).ok_or("a part of it cannot be copied")?;
            self.components.extend(used);
            Ok(copy)
        });
        if let Err(why) = &copy {
            self.notes.push(format!(
                "{what} is in the OBI and not in the OpenAPI document: {why}"
            ));
        }
        copy.ok()
    }
    /// One member's own schema.
    fn member(&mut self, one: &Exposed, member: &str) -> Option<Value> {
        let own = format!("{}/properties/{}", one.input.as_ref()?, token(member));
        self.schema(&own, &format!("{}: {member}", one.key))
    }
    /// Names what the input says of all its members together, which no part of a request can say.
    fn conditions(&mut self, one: &Exposed) {
        let input = one
            .input
            .as_ref()
            .and_then(|at| self.document.value().at(at));
        let Some(input) = input else { return };
        // Without its patterns, `additionalProperties` would mean other members.
        let patterns = one.body == Body::Rest && input.get("patternProperties").is_some();
        // With every slot required, the remaining minimum in the body
        // accounts for the full constraint. Optional slots can vary it.
        let minimum = one.body_minimum.is_some() && one.slots.iter().all(|slot| slot.required);
        let left = keywords(input).filter(|name| {
            if minimum && name == "minProperties" {
                return false;
            }
            !REPEATED.contains(&&**name) || (patterns && name == "additionalProperties")
        });
        let left: Vec<_> = left.collect();
        if !left.is_empty() {
            self.notes.push(format!(
                "{}: the input's {} is in the OBI and not in the OpenAPI document, as the members stand in places of their own",
                one.key,
                left.join(", ")
            ));
        }
    }

    fn operation(&mut self, one: &Exposed) -> Value {
        let mut described = json!({"responses": self.responses(one)});
        if one.binding == format!("{}.{SOURCE}", one.key) {
            described["operationId"] = one.key.clone().into(); // One at most, so its first address.
        }
        let operation = self.document.operation(&one.key).expect("checked");
        if let Some(text) = operation.description() {
            described["description"] = text.into();
        }
        let mut parameters = Vec::new();
        for slot in &one.slots {
            let mut schema = self.member(one, &slot.member).unwrap_or(match slot.list {
                true => json!({"type": "array", "items": {"type": slot.scalar.name()}}),
                false => json!({"type": slot.scalar.name()}),
            });
            if !slot.except.is_empty() {
                schema = json!({"type": "string", "allOf": [schema], "not": {"enum": slot.except}});
            }
            parameters.push(json!({"name": slot.wire, "in": slot.at.name(), "required": slot.required, "schema": schema}));
        }
        if !parameters.is_empty() {
            described["parameters"] = parameters.into();
        }
        let schema = match &one.body {
            Body::Nothing => None,
            Body::Whole => self.schema(
                &format!("/operations/{}/input", token(&one.key)),
                &format!("{}: the input", one.key),
            ),
            Body::Rest if one.slots.is_empty() => self.schema(
                &format!("/operations/{}/input", token(&one.key)),
                &format!("{}: the input", one.key),
            ),
            Body::Rest => Some(self.rest(one)),
            Body::Member(member) => self.member(one, member),
        };
        if !one.slots.is_empty() || matches!(one.body, Body::Member(_)) {
            self.conditions(one);
        }
        if one.body == Body::Nothing {
            return described;
        }
        described["requestBody"] = json!({"required": one.body_required, "content": representation(one.place.request, schema)});
        if one.place.request == Representation::Text {
            described["requestBody"]["description"] = "Send the string as UTF-8. Do not add a signature and preserve every leading U+FEFF in the value.".into();
        }
        described
    }

    /// The input without the members that have a place of their own.
    fn rest(&mut self, one: &Exposed) -> Value {
        let (document, at) = (self.document, one.input.as_deref().unwrap_or_default());
        let input = document.value().at(at).expect("read before");
        let placed = |name: &str| one.slots.iter().any(|slot| slot.member == name);
        let names = input
            .get("properties")
            .and_then(|it| it.members())
            .into_iter()
            .flatten();
        let mut rest = json!({"type": "object"});
        if let Some(minimum) = one.body_minimum.filter(|n| *n > 0) {
            rest["minProperties"] = minimum.into();
        }
        for name in names
            .filter_map(|member| Some(member.name.as_str()?.into_owned()))
            .filter(|name| !placed(name))
        {
            rest["properties"][&name] = self.member(one, &name).unwrap_or(json!({}));
        }
        for name in ["additionalProperties", "propertyNames"] {
            if name == "additionalProperties" && input.get("patternProperties").is_some() {
                continue; // Named in `conditions`.
            }
            let what = format!("{}: the input's {name}", one.key);
            if let Some(copy) = self.schema(&format!("{at}/{name}"), &what) {
                rest[name] = copy;
            }
        }
        // Even an omitted parameter reserves its member. A closed body
        // already excludes it by leaving it out of properties.
        if rest["additionalProperties"] != false {
            for slot in &one.slots {
                rest["properties"][&slot.member] = false.into();
            }
        }
        let required = input
            .get("required")
            .and_then(|it| it.elements())
            .into_iter()
            .flatten();
        let required: Vec<_> = required
            .filter_map(|it| Some(it.as_str()?.into_owned()))
            .filter(|name| !placed(name))
            .collect();
        if !required.is_empty() {
            rest["required"] = json!(required);
        }
        rest
    }

    /// Every answer that this package or the host can give here.
    fn responses(&mut self, one: &Exposed) -> Value {
        let (place, mut all) = (&one.place, json!({}));
        let output = self.schema(
            &format!("/operations/{}/output", token(&one.key)),
            &format!("{}: the output", one.key),
        );
        if self.edition == Edition::V31 && one.several() && output.is_some() {
            // OpenAPI 3.1 has no word for the schema of one of them.
            self.notes.push(format!(
                "{}: what each value is stands in the OBI and not in the OpenAPI document",
                one.key
            ));
        }
        if !self.at.own_reading {
            for (status, text) in refusals(one.body != Body::Nothing, !one.place.except.is_empty())
            {
                let mut refusal = json!({"description": text, "content": {(REASON): {"schema": {"type": "string"}}}});
                if status == 415 {
                    refusal["headers"]["Accept-Encoding"] = json!({
                        "description": "Only for a content coding refusal. Send the uncoded body without Content-Encoding.",
                        "schema": {"type": "string", "enum": ["identity"]}
                    });
                }
                all[status.to_string()] = refusal;
            }
        }
        for (key, response) in &place.fails {
            all[key] = response.clone();
        }
        for status in &place.outcomes {
            all[status.to_string()] = json!({"description": "A value of the operation", "content": {"application/json": content(output.clone())}});
        }
        if !one.several() {
            all[place.empty.to_string()] = json!({"description": "Success without a value"});
        }
        if one.void {
            return all;
        }
        all[place.success.to_string()] = match place.stream {
            Some(stream) => {
                let content = match self.edition {
                    Edition::V31 => json!({}),
                    Edition::V32 => stream_content(stream, output),
                };
                json!({"description": "Each value of the operation as it comes. An answer that is cut off is a failure", "content": {(stream.media()): content}})
            }
            None => {
                let description = if place.response == Representation::Text {
                    "The operation's value. From the response bytes, remove exactly one leading UTF-8 signature if present. Keep every subsequent U+FEFF."
                } else {
                    "The operation's value"
                };
                json!({"description": description, "content": representation(place.response, output)})
            }
        };
        all
    }

    fn openapi(&mut self, paths: Value) -> Result<Value, Unfit> {
        let text = |name: &str| {
            self.document
                .value()
                .get(name)
                .and_then(|it| Some(it.as_str()?.into_owned()))
        };
        let version = match self.edition {
            Edition::V31 => "3.1.1",
            Edition::V32 => "3.2.1",
        };
        let mut openapi = json!({"openapi": version, "paths": paths, "servers": [{"url": self.at.server}], "info": {
            "title": text("name").unwrap_or("Operations".into()), "version": text("version").unwrap_or("0".into())}});
        if let Some(text) = text("description") {
            openapi["info"]["description"] = text.into();
        }
        for name in &self.components {
            let copy = exact(&self.moved, &format!("/schemas/{name}"));
            let copy = copy.ok_or_else(|| {
                Unfit::all(
                    Limit::Package,
                    format!("a part of the schema {name} cannot be copied"),
                )
            })?;
            openapi["components"]["schemas"][name] = copy;
        }
        if let Some((name, scheme)) = &self.at.sign_in {
            openapi["components"]["securitySchemes"][name] = scheme.clone();
            openapi["security"] = json!([{name: []}]);
        }
        Ok(openapi)
    }

    /// The parts of the OBI that are copied, each with its exact text.
    fn parts(&self, all: &[Exposed]) -> Result<Vec<(String, String)>, Unfit> {
        let member = |of: JsonRef<'_>, name: &str| {
            Some((name.to_owned(), of.get(name)?.text().into_owned()))
        };
        let root = self.document.value();
        let mut parts: Vec<_> = ["openbindings", "name", "version", "description"]
            .iter()
            .filter_map(|name| member(root, name))
            .collect();
        let place = |one: &Exposed| format!("/operations/{}", token(&one.key));
        let (used, elsewhere) = self.schemas.needs(all.iter().map(place));
        let there = |target: &String| {
            all.iter().any(|one| {
                one.place.except.is_empty() && target.starts_with(&format!("{}/", place(one)))
            })
        };
        if let Some(target) = elsewhere.iter().find(|target| !there(target)) {
            return Err(Unfit::all(
                Limit::Package,
                format!("a schema uses {target}, which callers do not get"),
            ));
        }
        let operation = |one: &Exposed| {
            let stated = root.at(&place(one)).expect("checked");
            let mut told: Vec<_> = TOLD
                .iter()
                .filter_map(|name| member(stated, name))
                .collect();
            // The kind checks no input, so the operation itself says what is one at none of its
            // addresses.
            let same: Vec<_> = all.iter().filter(|other| other.key == one.key).collect();
            let never = |other: &Exposed, slot: &Slot, text: &String| {
                other
                    .slots
                    .iter()
                    .any(|it| it.member == slot.member && it.except.contains(text))
            };
            let mut narrow = json!({});
            for slot in &one.slots {
                let texts = slot
                    .except
                    .iter()
                    .filter(|text| same.iter().all(|other| never(other, slot, text)));
                let texts: Vec<_> = texts.collect();
                if !texts.is_empty() {
                    narrow[&slot.member] = json!({"not": {"enum": texts}});
                }
            }
            if let Some((_, input)) = told
                .iter_mut()
                .find(|(name, _)| name == "input")
                .filter(|_| narrow != json!({}))
            {
                *input = format!(r#"{{"allOf":[{input}],"type":"object","properties":{narrow}}}"#);
            }
            (one.key.clone(), object(&told))
        };
        parts.push((
            "operations".into(),
            object(&all.iter().map(operation).collect::<Vec<_>>()),
        ));
        let schema = |name: &String| {
            (
                untoken(name),
                root.at(&format!("/schemas/{name}"))
                    .expect("used")
                    .text()
                    .into_owned(),
            )
        };
        if !used.is_empty() {
            parts.push((
                "schemas".into(),
                object(&used.iter().map(schema).collect::<Vec<_>>()),
            ));
        }
        Ok(parts)
    }
}

/// OpenAPI 3.2 §4.14.3.1 describes a record separately from the whole stream.
/// For events (§4.14.4), `$json(data)` recovers the operation's value from a string.
fn stream_content(stream: Stream, output: Option<Value>) -> Value {
    match stream {
        Stream::Lines => output.map_or(json!({}), |item| json!({"itemSchema": item})),
        Stream::Events => {
            let mut data = json!({"type": "string", "contentMediaType": "application/json"});
            if let Some(schema) = output {
                data["contentSchema"] = schema;
            }
            json!({"itemSchema": {
                "type": "object", "required": ["data"], "properties": {"data": data}
            }})
        }
    }
}

fn representation(kind: Representation, schema: Option<Value>) -> Value {
    // Raw HTTP octets have no JSON string schema. The OBI retains the Base64 schema.
    let body = if kind == Representation::Binary {
        json!({})
    } else {
        content(schema)
    };
    json!({(kind.media()): body})
}

fn content(schema: Option<Value>) -> Value {
    schema.map_or(json!({}), |schema| json!({"schema": schema}))
}
