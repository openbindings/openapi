//! What the schemas of a value in a 3.2 form or list of parts say of it: its types, its items, and
//! with its Encoding Object whether it is encoded text (OA32-020, OA31-084). The original schemas
//! are read. The reduced copy of a form's schema is written from this too, and leaves out what
//! lies further in.
use super::{
    ALL, DEFECT, Issue, Position, Reader, References, SchemaIssue, TYPE_NAMES, UNSUPPORTED,
    type_bit, type_index,
};
use crate::{Error, analysis, form::indexed, projection::J};
use dynamic_openapi_client::{Limits, exact::Value, graph::ReferenceKind};
use std::collections::{BTreeMap, BTreeSet};

/// What is known across the member, rather than just the supplied key.
pub(crate) enum QueryCoding {
    Encoded,
    PlainString,
    IncludesPlainValues { plain_scalar: bool },
}

/// One step from a value into it.
#[derive(Clone)]
pub(crate) enum Step {
    Member(String),
    Item(usize),
}

/// What is left of the work for one request, and the patterns compiled for it.
pub(crate) struct SchemaWork {
    work: usize,
    patterns: BTreeMap<Site, Option<Pattern>>,
}

/// A compiled pattern, the work that each byte of a name costs, which grows with its size, and
/// the names it has read. Every item of a list has the same few names.
struct Pattern {
    regex: regex::Regex,
    per_byte: usize,
    read: BTreeMap<String, bool>,
}
impl SchemaWork {
    pub fn new(limits: &Limits) -> Self {
        Self {
            work: limits.schema_fact_work,
            patterns: BTreeMap::new(),
        }
    }
}

/// A `Content-Transfer-Encoding` header of an Encoding Object, with the codings its schema lists.
#[derive(Default)]
pub(crate) struct Transfer {
    required: bool,
    codings: Vec<String>,
}
impl Transfer {
    /// Whether the part needs a coding that the header leaves open. A part without the header has
    /// `7bit` (OA32-026).
    pub fn open(&self) -> bool {
        let codings = self
            .codings
            .iter()
            .map(|coding| coding.to_ascii_lowercase());
        let codings = codings.collect::<BTreeSet<_>>();
        self.required && codings.len() > 1 && !codings.contains("7bit")
    }
}

type Site = (usize, usize);

/// The schemas that describe one value: every one of `all`, and of each group in `any` the
/// entries of one `anyOf`.
#[derive(Clone, Default)]
struct Found {
    all: Vec<Value>,
    any: Vec<Vec<Found>>,
}
impl Found {
    fn is_empty(&self) -> bool {
        self.all.is_empty() && self.any.is_empty()
    }
}

/// What schemas say of a value: the types they leave it, where they constrain them, and their
/// annotations.
#[derive(Default)]
struct Says {
    types: Option<u8>,
    notes: Notes,
}
/// The annotations of a string: every `contentEncoding`, `format: binary` and `contentMediaType`.
#[derive(Default)]
struct Notes {
    codings: Vec<Value>,
    binary: bool,
    media: bool,
}
impl Notes {
    fn of(schema: &Value) -> Self {
        Self {
            codings: Vec::from_iter(schema.get("contentEncoding")),
            binary: (schema.get("format")).is_some_and(|format| format.as_str() == Some("binary")),
            media: schema.get("contentMediaType").is_some(),
        }
    }
    fn add(&mut self, other: Self) {
        self.codings.extend(other.codings);
        self.binary |= other.binary;
        self.media |= other.media;
    }
    /// The one coding, as first written, or a refusal where they are several or one is no token.
    fn coding(&self) -> Result<Option<String>, Issue> {
        let mut one: Option<String> = None;
        for coding in &self.codings {
            let name = coding.as_str().filter(|name| analysis::token(name));
            let name = name.ok_or(DEFECT)?;
            match &one {
                Some(one) if !one.eq_ignore_ascii_case(name) => return Err(DEFECT),
                Some(_) => {}
                None => one = Some(name.to_owned()),
            }
        }
        Ok(one)
    }
}
impl Says {
    fn and(&mut self, types: Option<u8>, notes: Notes) {
        if let Some(types) = types {
            self.types = Some(self.types.map_or(types, |own| own & types));
        }
        self.notes.add(notes);
    }
    fn admits_array(&self) -> bool {
        let array = 1 << type_index("array").expect("a type name");
        self.types.is_none_or(|types| types & array != 0)
    }
}

impl Reader<'_> {
    /// Whether a string at `steps` is encoded text. `whole` describes the value that the steps
    /// start from, `each` every item of it, and `part` is the Encoding Object of the multipart part
    /// that the string is. A schema that cannot be read declares no coding, so that what depends on
    /// one is refused.
    pub fn coded(
        &self,
        [whole, each]: [Option<&Value>; 2],
        steps: &[Step],
        part: Option<&Value>,
        shared: &mut SchemaWork,
    ) -> Result<bool, Error> {
        if let Some(part) = part
            && self.declares_transfer(part, shared)?
        {
            return Ok(true);
        }
        self.schema_coded(whole, each, steps, shared, References::Form)
    }

    /// Read a whole-query member’s coding for a nested form or sequence.
    pub fn nested_query_coded(
        &self,
        whole: Option<&Value>,
        steps: &[Step],
        shared: &mut SchemaWork,
    ) -> Result<bool, Error> {
        self.schema_coded(whole, None, steps, shared, References::NestedQueryCoding)
    }

    /// OA31-078 compares all admitted representations, including each
    /// item of an array. An annotation on a scalar or a single prefix
    /// item alone cannot establish that every occurrence is encoded text.
    pub fn query_text_only(
        &self,
        whole: Option<&Value>,
        name: &str,
        shared: &mut SchemaWork,
    ) -> Result<Option<QueryCoding>, Error> {
        let mut search = Search {
            reader: self,
            references: References::NestedQueryCoding,
            shared,
            position: Position::Body,
            reading: BTreeSet::new(),
            depth: 0,
            again: false,
            closed: false,
            unevaluated: false,
            nonuniform: false,
        };
        match search.query_text_only(whole, name) {
            Err(Issue::Stopped(error)) => Err(error),
            Ok(known) if !search.unevaluated && !search.nonuniform && !search.again => Ok(known),
            _ => Ok(None),
        }
    }

    fn schema_coded(
        &self,
        whole: Option<&Value>,
        each: Option<&Value>,
        steps: &[Step],
        shared: &mut SchemaWork,
        references: References,
    ) -> Result<bool, Error> {
        let mut search = Search {
            reader: self,
            references,
            shared,
            position: Position::Body,
            reading: BTreeSet::new(),
            depth: 0,
            again: false,
            closed: false,
            unevaluated: false,
            nonuniform: false,
        };
        let coded = search.coded(whole, each, steps);
        match coded {
            Err(Issue::Stopped(error)) => Err(error),
            // The client refuses the member, and says which kind of pattern it does not read.
            _ if search.unevaluated => Ok(true),
            coded => Ok(coded.unwrap_or(false)),
        }
    }

    /// The reduced copy of the schemas in `roots`, which describe one member of a form.
    pub(super) fn reduced(&self, roots: &[Value], work: &mut usize) -> Result<J, Issue> {
        let mut shared = SchemaWork {
            work: *work,
            patterns: BTreeMap::new(),
        };
        let found = Found {
            all: roots.to_vec(),
            any: Vec::new(),
        };
        let reduced = Search {
            reader: self,
            references: References::Form,
            shared: &mut shared,
            position: Position::Property,
            reading: BTreeSet::new(),
            depth: 0,
            again: false,
            closed: true,
            unevaluated: false,
            nonuniform: false,
        }
        .reduced(&found, &roots[0], true);
        *work = shared.work;
        reduced
    }

    /// Whether the Encoding Object of a multipart part has a `Content-Transfer-Encoding` header
    /// whose schema requires one coding, which declares it (OA31-084).
    pub fn declares_transfer(&self, part: &Value, shared: &mut SchemaWork) -> Result<bool, Error> {
        let headers = part.get("headers");
        let named = (headers
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten())
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-transfer-encoding"))
        .last();
        let Some((_, header)) = named else {
            return Ok(false);
        };
        Ok(self.transfer(&header, shared)?.codings.len() == 1)
    }

    /// What a `Content-Transfer-Encoding` header says. One that cannot be read says nothing.
    pub fn transfer(&self, header: &Value, shared: &mut SchemaWork) -> Result<Transfer, Error> {
        let Ok(header) = analysis::resolved(self.document, header, ReferenceKind::Header) else {
            return Ok(Transfer::default());
        };
        let schemas = match self.header_schemas(header.get("schema"), &mut shared.work) {
            Err(Issue::Stopped(error)) => return Err(error),
            schemas => schemas.unwrap_or_default(),
        };
        let mut codings = Vec::new();
        for schema in schemas {
            let listed = match schema.get("const") {
                Some(only) => vec![only],
                None => (schema.get("enum").as_ref().and_then(Value::elements))
                    .into_iter()
                    .flatten()
                    .collect(),
            };
            codings.extend(
                listed
                    .iter()
                    .filter_map(|coding| coding.as_str().map(str::to_owned)),
            );
        }
        Ok(Transfer {
            required: header.get("required").and_then(|r| r.as_bool()) == Some(true),
            codings,
        })
    }

    /// The schemas that `$ref`, `allOf`, `anyOf` and `oneOf` reach from a header's.
    fn header_schemas(&self, schema: Option<Value>, work: &mut usize) -> Result<Vec<Value>, Issue> {
        let (mut out, mut pending, mut seen) =
            (Vec::new(), Vec::from_iter(schema), BTreeSet::new());
        while let Some(next) = pending.pop() {
            for part in self.chain(&next, Position::Property, work)? {
                if !seen.insert(site(&part)) {
                    continue;
                }
                for group in ["allOf", "anyOf", "oneOf"] {
                    if let Some(group) = part.get(group) {
                        pending.extend(group.elements().ok_or(DEFECT)?);
                    }
                }
                out.push(part);
            }
        }
        Ok(out)
    }
}

/// Take `price` from the work that is left.
fn charge(limits: &Limits, work: &mut usize, price: usize) -> Result<(), Issue> {
    *work = work.checked_sub(price).ok_or_else(|| {
        let maximum = limits.schema_fact_work;
        Error::limited(
            "description-limit",
            "limits.schema_fact_work",
            "form schema analysis in steps",
            maximum,
            maximum.saturating_add(1),
        )
    })?;
    Ok(())
}

fn site(schema: &Value) -> Site {
    (schema.source_context().id, schema.location().start)
}

/// The types that one schema's own keywords leave a value.
fn own_types(schema: &Value) -> Result<Option<u8>, Issue> {
    if schema.as_bool() == Some(false) {
        return Ok(Some(0));
    }
    let Some(ty) = schema.get("type") else {
        return Ok(None);
    };
    match ty.elements() {
        Some(names) => names
            .map(|name| type_bit(&name))
            .try_fold(0, |all, bit| Ok(all | bit?)),
        None => type_bit(&ty),
    }
    .map(Some)
}

struct Search<'a> {
    reader: &'a Reader<'a>,
    references: References,
    shared: &'a mut SchemaWork,
    position: Position,
    /// The schemas being read, which say nothing more where a cycle reaches them again.
    reading: BTreeSet<Site>,
    depth: usize,
    /// Whether a cycle left a schema out.
    again: bool,
    /// Whether to refuse a keyword with an entry that states no type where a cycle left a schema
    /// out of it. Whether such an entry makes the keyword ambiguous is not settled.
    closed: bool,
    /// Whether a pattern was needed that cannot be evaluated here.
    unevaluated: bool,
    /// A wildcard item read crossed a position-specific schema.
    nonuniform: bool,
}
impl Search<'_> {
    fn query_text_only(
        &mut self,
        whole: Option<&Value>,
        name: &str,
    ) -> Result<Option<QueryCoding>, Issue> {
        let root = Found {
            all: whole.cloned().into_iter().collect(),
            any: Vec::new(),
        };
        let member = self.member(&root, name)?;
        self.position = Position::Property;
        let Some(says) = self.says(&member)? else {
            return Ok(None);
        };
        let string = 1 << type_index("string").expect("a type name");
        let array = 1 << type_index("array").expect("a type name");
        let null = 1 << type_index("null").expect("a type name");
        let types = says.types.unwrap_or(ALL) & !null;
        let scalar = says.notes.coding()?.is_some();
        if types == string {
            return Ok(Some(if scalar {
                QueryCoding::Encoded
            } else {
                QueryCoding::PlainString
            }));
        }
        if !says.admits_array() || types & !(string | array) != 0 {
            return Ok(None);
        }
        // A wildcard item read deliberately does not select prefixItems[0].
        let items = self.item(&member, None)?;
        let Some(item) = self.says(&items)? else {
            return Ok(None);
        };
        if item.types.map(|k| k & !null) != Some(string) {
            return Ok(None);
        }
        let coded = item.notes.coding()?.is_some();
        Ok(Some(if coded && (types & string == 0 || scalar) {
            QueryCoding::Encoded
        } else {
            QueryCoding::IncludesPlainValues {
                plain_scalar: types & string != 0 && !scalar,
            }
        }))
    }

    fn coded(
        &mut self,
        whole: Option<&Value>,
        each: Option<&Value>,
        steps: &[Step],
    ) -> Result<bool, Issue> {
        let mut found = Found {
            all: whole.cloned().into_iter().collect(),
            any: Vec::new(),
        };
        let mut each = each.cloned();
        for step in steps {
            found = match step {
                Step::Member(name) => self.member(&found, name)?,
                Step::Item(index) => self.item(&found, Some(*index))?,
            };
            self.position = Position::Property;
            // It describes the items of the body alone, and none further in.
            found.all.extend(each.take());
        }
        Ok((self.says(&found)?).is_some_and(|says| !says.notes.codings.is_empty()))
    }

    /// The reduced copy of what `found` says, written `at`. A schema with `prefixItems` says
    /// nothing of all the items alike.
    fn reduced(&mut self, found: &Found, at: &Value, items: bool) -> Result<J, Issue> {
        let says = self.says(found)?.unwrap_or_default();
        let mut members = BTreeMap::<String, J>::new();
        // One that leaves a value every type is written like one without `type`.
        if let Some(types) = says.types.filter(|&types| types != ALL) {
            let named = (TYPE_NAMES.iter().enumerate()).filter(|(bit, _)| types & (1 << bit) != 0);
            let mut names: Vec<_> = named.map(|(_, name)| J::Str((*name).into())).collect();
            let types = match names.len() {
                0 => return Err(SchemaIssue::empty_types(at, true)),
                1 => names.remove(0),
                _ => J::Arr(names),
            };
            members.insert("type".into(), types);
        }
        if let Some(coding) = says.notes.coding()? {
            members.insert("contentEncoding".into(), J::Str(coding));
        }
        if says.notes.binary {
            members.insert("format".into(), J::Str("binary".into()));
        }
        // Pull only needs the annotation's presence for its binary spelling notice.
        if says.notes.media {
            members.insert("contentMediaType".into(), J::Bool(true));
        }
        if items && says.admits_array() {
            let each = self.item(found, None)?;
            if !each.is_empty() {
                let at = each.all.first().unwrap_or(at).clone();
                members.insert("items".into(), self.reduced(&each, &at, false)?);
            }
        }
        Ok(J::Obj(members.into_iter().collect()))
    }

    /// The schemas that `$ref` and `allOf` reach, and the groups of alternatives beside them.
    fn read(&mut self, found: &Found) -> Result<Found, Issue> {
        let (mut all, mut any) = (Vec::new(), found.any.clone());
        let (mut pending, mut seen) = (found.all.clone(), BTreeSet::new());
        while let Some(next) = pending.pop() {
            for part in self.reader.reference_chain(
                &next,
                self.position,
                &mut self.shared.work,
                self.references,
            )? {
                let site = site(&part);
                if self.reading.contains(&site) {
                    self.again = true;
                    continue;
                }
                if !seen.insert(site) {
                    continue;
                }
                let entry = self.position == Position::Body || part.location().pointer.is_empty();
                if !indexed(&part, false, entry) {
                    return Err(DEFECT);
                }
                if let Some(entries) = part.get("allOf") {
                    pending.extend(entries.elements().ok_or(DEFECT)?);
                }
                for keyword in ["anyOf", "oneOf"] {
                    if let Some(entries) = part.get(keyword) {
                        let entry = |entry| Found {
                            all: vec![entry],
                            any: Vec::new(),
                        };
                        any.push(entries.elements().ok_or(DEFECT)?.map(entry).collect());
                    }
                }
                all.push(part);
            }
        }
        Ok(Found { all, any })
    }

    /// Go on to the alternatives beside the schemas of `read`, which a cycle leaves out there.
    fn within<T>(
        &mut self,
        read: &Found,
        go: impl FnOnce(&mut Self) -> Result<T, Issue>,
    ) -> Result<T, Issue> {
        if self.depth >= self.reader.limits.schema_fact_depth {
            return Err(Error::limited(
                "description-limit",
                "limits.schema_fact_depth",
                "form schema alternatives in depth",
                self.reader.limits.schema_fact_depth,
                self.depth + 1,
            )
            .into());
        }
        let sites: Vec<_> = read.all.iter().map(site).collect();
        self.reading.extend(sites.iter().copied());
        self.depth += 1;
        let result = go(self);
        self.depth -= 1;
        for site in &sites {
            self.reading.remove(site);
        }
        result
    }

    /// What the schemas say of their value. `None` where a cycle leaves nothing to read.
    fn says(&mut self, found: &Found) -> Result<Option<Says>, Issue> {
        let read = self.read(found)?;
        if read.is_empty() {
            return Ok(None);
        }
        let mut says = Says::default();
        for schema in &read.all {
            says.and(own_types(schema)?, Notes::of(schema));
        }
        self.within(&read, |search| {
            for entries in &read.any {
                if let Some(union) = search.alternatives(entries)? {
                    says.and(union.types, union.notes);
                }
            }
            Ok(())
        })?;
        Ok(Some(says))
    }

    /// What `anyOf` or `oneOf` says. One with an entry that leaves its value every type is
    /// ambiguous and says nothing (OA32-020).
    fn alternatives(&mut self, entries: &[Found]) -> Result<Option<Says>, Issue> {
        let mut union: Option<Says> = None;
        let mut unsettled = false;
        for entry in entries {
            let before = std::mem::take(&mut self.again);
            let says = self.says(entry)?;
            let again = self.again;
            self.again |= before;
            if self.closed && again && says.as_ref().is_none_or(|says| says.types.is_none()) {
                unsettled = true;
                continue;
            }
            let Some(says) = says else {
                continue;
            };
            let Some(types) = says.types else {
                return Ok(None);
            };
            let union = union.get_or_insert_default();
            union.types = Some(union.types.unwrap_or(0) | types);
            // An entry that no value satisfies supplies none.
            if types != 0 {
                union.notes.add(says.notes);
            }
        }
        if unsettled {
            return Err(UNSUPPORTED);
        }
        Ok(union)
    }

    /// The schemas of the item at `index`, or those that describe every item alike.
    fn item(&mut self, found: &Found, index: Option<usize>) -> Result<Found, Issue> {
        let read = self.read(found)?;
        // Even when another allOf branch describes every item's type,
        // an annotation at a specific position may affect its coding.
        if index.is_none()
            && read
                .all
                .iter()
                .any(|list| list.get("prefixItems").is_some())
        {
            self.nonuniform = true;
        }
        let own = |list: &Value| match (list.get("prefixItems"), index) {
            (Some(_), None) => None,
            (Some(first), Some(index)) => first.at(index).or_else(|| list.get("items")),
            (None, _) => list.get("items"),
        };
        let mut items = Found {
            all: read.all.iter().filter_map(own).collect(),
            any: Vec::new(),
        };
        self.within(&read, |search| {
            for entries in &read.any {
                if search.alternatives(entries)?.is_some() {
                    items.any.extend(search.entries_items(entries, index)?);
                }
            }
            Ok(())
        })?;
        Ok(items)
    }

    /// The item schemas that the entries of an unambiguous keyword supply, itself the entries of
    /// an `anyOf`: those of every entry that admits an array, or none where one of them has none.
    fn entries_items(
        &mut self,
        entries: &[Found],
        index: Option<usize>,
    ) -> Result<Option<Vec<Found>>, Issue> {
        let mut supplied = Vec::new();
        for entry in entries {
            // One that a cycle reaches again says nothing.
            if !(self.says(entry)?).is_some_and(|says| says.admits_array()) {
                continue;
            }
            let items = self.item(entry, index)?;
            if items.is_empty() {
                return Ok(None);
            }
            supplied.push(items);
        }
        Ok((!supplied.is_empty()).then_some(supplied))
    }

    /// The schemas of the member `name`. A form's schema is not read through `anyOf` and `oneOf`,
    /// but where one entry alone supplied a list's items, it is the schema of the item.
    fn member(&mut self, found: &Found, name: &str) -> Result<Found, Issue> {
        let mut member = Found::default();
        let direct = Found {
            all: found.all.clone(),
            any: Vec::new(),
        };
        for schema in self.read(&direct)?.all {
            self.declared(&schema, name, &mut member.all)?;
        }
        for entries in &found.any {
            if let [only] = entries.as_slice() {
                let only = self.member(only, name)?;
                member.all.extend(only.all);
                member.any.extend(only.any);
            }
        }
        Ok(member)
    }

    /// What one object schema says of the member `name`: `properties` and every matching pattern
    /// or, where it has neither, `additionalProperties`.
    fn declared(&mut self, schema: &Value, name: &str, out: &mut Vec<Value>) -> Result<(), Issue> {
        let own = schema.get("properties").and_then(|p| p.get(name));
        let mut declared = own.is_some();
        out.extend(own);
        // A boolean or an empty schema says nothing in the other two keywords.
        let says = |schema: &Value| schema.members().is_some_and(|mut m| m.next().is_some());
        if let Some(patterns) = schema.get("patternProperties") {
            for (pattern, schema) in patterns.members().ok_or(DEFECT)? {
                match self.matches(pattern, &schema, name)? {
                    None => self.unevaluated = true,
                    Some(false) => {}
                    Some(true) => {
                        declared = true;
                        out.extend(Some(schema).filter(says));
                    }
                }
            }
        }
        if !declared {
            out.extend(schema.get("additionalProperties").filter(says));
        }
        Ok(())
    }

    /// Whether `name` matches a pattern, by the engine and the translation that the client uses.
    /// `None` when it is no pattern that this engine evaluates.
    fn matches(
        &mut self,
        pattern: &str,
        schema: &Value,
        name: &str,
    ) -> Result<Option<bool>, Issue> {
        let site = site(schema);
        if !self.shared.patterns.contains_key(&site) {
            let compiled = self.compile(pattern)?;
            self.shared.patterns.insert(site, compiled);
        }
        let Some(Some(pattern)) = self.shared.patterns.get_mut(&site) else {
            return Ok(None);
        };
        let known = pattern.read.get(name).copied();
        let price = match known {
            Some(_) => 1,
            None => (name.len().saturating_add(1)).saturating_mul(pattern.per_byte),
        };
        charge(self.reader.limits, &mut self.shared.work, price)?;
        Ok(Some(known.unwrap_or_else(|| {
            let matched = pattern.regex.is_match(name);
            pattern.read.insert(name.to_owned(), matched);
            matched
        })))
    }

    /// Only compiling tells how large a pattern gets, so the size it may take grows until it fits
    /// or the work is spent. What this costs, and what reading a name costs, is as in the client.
    fn compile(&mut self, pattern: &str) -> Result<Option<Pattern>, Issue> {
        // Translating takes quadratic time, and folding the case of a class walks all of it.
        let folds = pattern.split("(?").skip(1).any(|group| {
            let flags = group.split([':', ')']).next();
            flags.is_some_and(|flags| flags.contains('i'))
        });
        let price = pattern.len() / 2 + if folds { 1500 } else { 0 };
        let parsing = (pattern.len().saturating_mul(price)).saturating_add(1000);
        let mut size: usize = 1 << 12;
        loop {
            let price = parsing.saturating_add(size / 128);
            charge(self.reader.limits, &mut self.shared.work, price)?;
            let Ok(translated) = jsonschema_regex::to_rust_regex(pattern) else {
                return Ok(None);
            };
            match (regex::RegexBuilder::new(&translated).size_limit(size)).build() {
                Ok(regex) => {
                    return Ok(Some(Pattern {
                        regex,
                        per_byte: (size >> 13).max(1),
                        read: BTreeMap::new(),
                    }));
                }
                Err(regex::Error::CompiledTooBig(_)) => size = size.saturating_mul(4),
                Err(_) => return Ok(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dynamic_openapi_client::{Cancellation, Document};

    /// Every item of a list has the same name, so its pattern reads it once.
    #[test]
    fn a_pattern_reads_a_name_once() {
        let text = r#"{"openapi":"3.2.0","info":{"title":"T","version":"1"},"components":{"schemas":{
            "S":{"patternProperties":{"^(a?){20000}":{"items":{"contentEncoding":"base64"}}}}}}}"#;
        let limits = Limits::default();
        let document = Document::parse(text.as_bytes(), None, limits.clone()).unwrap();
        let cancellation = Cancellation::default();
        let reader = Reader {
            document: &document,
            limits: &limits,
            control: &openbindings::NeverCancelled,
            cancellation: &cancellation,
            openapi30: false,
            openapi32: true,
        };
        let schema = document.root().get("components").unwrap();
        let schema = schema.get("schemas").unwrap().get("S").unwrap();
        let mut work = SchemaWork::new(&limits);
        let mut spent = |name: &str, index| {
            let before = work.work;
            let steps = [Step::Member(name.to_owned()), Step::Item(index)];
            let coded = reader.coded([Some(&schema), None], &steps, None, &mut work);
            assert!(coded.unwrap());
            before - work.work
        };
        let name = "a".repeat(100);
        let first = spent(&name, 0);
        let second = spent(&name, 1);
        let other = spent(&"b".repeat(100), 0);
        assert!(second < 20, "{first} {second}");
        // The other name costs its bytes, by the size of the pattern. Compiling is over.
        assert!(other > 101 * 100, "{first} {second} {other}");
        assert!(first > other + 1000, "{first} {other}");
    }
}
