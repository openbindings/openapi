//! What a caller is told: the operations at their addresses, as an OBI whose source is an
//! OpenAPI document.
mod failures;
mod responses;
mod schema;
mod security;

use crate::{
    At, Exposed, Exposures, Limit, Logins, Representation, Unfit,
    exposed::{QUERY, Slot, has_field},
    place::{Body, Carries, Form, Stream},
    schemas::{Schemas, token, untoken},
    split::{Placed, Split},
    text::object,
};
use openbindings::{ConformantDocument, Document, JsonRef};
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{DirectLoopback, KIND_31, KIND_32, OpenApi, Options, Preflight};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What only the host knows of where its addresses stand. All of it is published.
#[derive(Clone, Debug, Default)]
pub struct Address {
    /// An absolute URL, with whatever the host puts before each path.
    pub server: String,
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
/// Where a Path Item of OpenAPI 3.2 has the methods without a field of their own.
const ADDITIONAL: &str = "additionalOperations";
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
        at.check().map_err(one)?;
        let mut wrong = self.logins.wrong(&self.all, edition);
        for one in &self.all {
            let method = one.method.as_str();
            if edition == Edition::V31 && (method == QUERY || !has_field(method)) {
                let why = format!(
                    "OpenAPI 3.1 has no field for the method {method}, and OpenAPI 3.2 has. Describe {} in that edition, or state another method",
                    one.path()
                );
                wrong.push(Unfit::new(&one.key, Limit::OpenApi, why));
            }
            wrong.extend(one.slots.iter().filter_map(|slot| {
                let why = slot.codec.told(slot.at, edition)?;
                let why = format!("{} cannot be described: {why}", slot.member);
                Some(Unfit::new(&one.key, Limit::OpenApi, why))
            }));
        }
        if !wrong.is_empty() {
            return Err(wrong);
        }
        let package = |why: String| one(Unfit::all(Limit::Package, why));
        let (source, failures) = failures::read(&self.document, &self.all, edition)?;
        let schemas = Schemas::read(&source).map_err(package)?;
        let moved = schemas.moved(&source).map_err(package)?;
        let mut writer = Writer {
            document: &self.document,
            source,
            failures,
            schemas,
            moved,
            edition,
            at,
            logins: &self.logins,
            notes: self.notes().to_vec(),
            components: BTreeSet::new(),
            splits: BTreeMap::new(),
            wrong: vec![],
        };

        let (mut paths, mut bindings) = (json!({}), json!({}));
        for one in &self.all {
            let item = &mut paths[one.paths_key()];
            let described = writer.operation(one);
            let method = one.method.as_str();
            match has_field(method) {
                true => item[method.to_lowercase()] = described,
                false => item[ADDITIONAL][method] = described,
            }
            writer.unauthorized(one);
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
        let openapi = writer.openapi(paths);
        if !writer.wrong.is_empty() {
            return Err(writer.wrong);
        }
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
    fn check(&self) -> Result<(), Unfit> {
        let whole = |url: http::Uri| {
            matches!(url.scheme_str(), Some("http" | "https"))
                && url.authority().is_some_and(|it| !it.as_str().contains('@'))
                && url.query().is_none()
        };
        if !self.server.parse().is_ok_and(whole) {
            return Err(Unfit::all(
                Limit::Mapping,
                "the server is an absolute http or https URL without a user, a password or a query",
            ));
        }
        Ok(())
    }
}

/// The input object, member by member, as the kind's binding data states it.
impl Exposed {
    fn data(&self, edition: Edition) -> Value {
        let method = self.method.as_str();
        let mut data = match has_field(method) {
            true => json!({"path": self.paths_key(), "method": method.to_lowercase()}),
            // Its key there, in the same letters (OA32-013).
            false => json!({"path": self.paths_key(), "additionalMethod": method}),
        };
        let mut map = json!({});
        for slot in &self.slots {
            map[slot.location()][&slot.wire] = slot.member.clone().into();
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
        let first = self.place.forms().next().expect("one at least");
        // With several, a caller names the one that it reads (OA31-105).
        if first != Form::One(Representation::Json) || self.place.negotiates() {
            data["responseMedia"] = first.media().into();
        }
        if !self.told.is_empty() {
            let told = self.told.iter();
            let told: serde_json::Map<_, _> = told
                .map(|it| (it.field.to_string(), it.member.clone().into()))
                .collect();
            data["output"] = json!({"header": told});
            if self.place.carries == Carries::Rest {
                data["output"]["body"] = "*".into();
            }
        }
        if let Some(stream) = self.place.stream {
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
    /// The same document, with the schemas of the stated failures among its shared schemas.
    source: Document,
    /// Where each of those stands, by its text.
    failures: BTreeMap<String, String>,
    schemas: Schemas,
    /// The document with its references as they read inside an OpenAPI document.
    moved: Document,
    edition: Edition,
    at: &'a Address,
    logins: &'a Logins,
    notes: Vec<String>,
    /// The places of the schemas that become components.
    components: BTreeSet<String>,
    /// What each part of a message says of its value, by the key of the binding.
    splits: BTreeMap<(String, Half), Split>,
    wrong: Vec<Unfit>,
}

/// The value that a message holds in several parts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Half {
    Input,
    Output,
}
impl Half {
    fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
    /// The members with places of their own.
    fn placed(self, one: &Exposed) -> Option<&Placed> {
        match self {
            Self::Input => one.placed.as_ref(),
            Self::Output => one.parted.as_ref(),
        }
    }
    /// Where the schema of the whole value stands.
    fn stands(self, one: &Exposed) -> Option<&str> {
        match self {
            Self::Input => one.input.as_deref(),
            Self::Output => one.parted.as_ref().map(|it| &*it.input),
        }
    }
}

impl Writer<'_> {
    fn operation(&mut self, one: &Exposed) -> Value {
        let mut described = json!({"responses": self.responses(one)});
        if one.binding == format!("{}.{SOURCE}", one.key) {
            described["operationId"] = one.key.clone().into(); // One at most, so its first address.
        }
        let operation = self.document.operation(&one.key).expect("checked");
        if let Some(text) = operation.description() {
            described["description"] = text.into();
        }
        let parameters = self.parameters(one);
        if !parameters.is_empty() {
            described["parameters"] = parameters.into();
        }
        let body = self.request_body(one);
        self.annotations(one, Half::Input);
        self.annotations(one, Half::Output);
        if let Some(body) = body {
            described["requestBody"] = body;
        }
        if let Some(security) = &one.place.security {
            described["security"] = security.clone().into();
        }
        described
    }

    /// A Parameter Object for each member outside the body.
    fn parameters(&mut self, one: &Exposed) -> Vec<Value> {
        let mut parameters = Vec::new();
        let open = self.logins.open(one);
        for slot in &one.slots {
            let mut schema = self
                .member(one, Half::Input, &slot.member)
                .unwrap_or_else(|| slot.value.schema());
            if !slot.except.is_empty() {
                schema = json!({"type": "string", "allOf": [schema], "not": {"enum": slot.except}});
            }
            // An open object would promise a member that arrives as the key.
            let keys = open.iter().filter(|(member, _)| *member == slot.member);
            let keys: Vec<_> = keys.map(|(_, key)| key).collect();
            if !keys.is_empty() {
                let none = keys.iter().map(|key| (key.name.clone(), false.into()));
                let none = Value::Object(none.collect());
                schema = json!({"type": "object", "allOf": [schema], "properties": none});
            }
            let mut parameter = slot.codec.describe(slot.at, schema);
            if !keys.is_empty() {
                let said = keys.iter().map(|key| {
                    format!(
                        "No member can have the name {}: a {} of that name is read as the key of the security scheme {}.",
                        key.name, if slot.at == At::Cookie { "cookie" } else { "query parameter" }, key.scheme
                    )
                });
                parameter["description"] = said.collect::<Vec<_>>().join(" ").into();
            }
            parameter["name"] = slot.wire.clone().into();
            parameter["in"] = slot.location().into();
            parameter["required"] = slot.required.into();
            parameters.push(parameter);
        }
        parameters
    }

    fn request_body(&mut self, one: &Exposed) -> Option<Value> {
        let schema = match &one.body {
            Body::Nothing => return None,
            Body::Whole => self.schema(
                &format!("/operations/{}/input", token(&one.key)),
                &format!("{}: the input", one.key),
            ),
            Body::Rest if one.slots.is_empty() => self.schema(
                &format!("/operations/{}/input", token(&one.key)),
                &format!("{}: the input", one.key),
            ),
            Body::Rest => Some(self.rest(one, Half::Input)),
            Body::Member(member) => self.member(one, Half::Input, member),
        };
        let mut body = json!({"required": one.body_required, "content": representation(one.place.request, schema)});
        if one.place.request == Representation::Text {
            body["description"] = "Send the string as UTF-8. Do not add a signature and preserve every leading U+FEFF in the value.".into();
        }
        Some(body)
    }

    fn openapi(&mut self, paths: Value) -> Value {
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
        for (name, schema) in self.shared() {
            openapi["components"]["schemas"][name] = schema;
        }
        self.security(&mut openapi);
        openapi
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
