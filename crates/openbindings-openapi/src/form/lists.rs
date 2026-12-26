//! Multipart content given as a list, the headers of its unnamed parts, and content nested in
//! one part or field (OA32-030, OA32-042, OA32-043).
//!
//! The client writes this content. Here each part gets what the binding and the request say of
//! it, and a value that the kind does not send is refused.
use super::*;
use crate::request::{PartHeader, PartHeaders, Totals, pointer_token};
use crate::sequence::{self, Framing};
use dynamic_openapi_client::{Document, graph::ReferenceKind};
use std::{collections::BTreeMap, sync::Arc};

/// A multipart body given as a list, for the client to frame.
pub(crate) enum List {
    Unnamed(Vec<Part<'static>>),
    FormData(Vec<FormField<'static>>),
}
/// The parts of each named member whose nested content holds a choice or a header.
pub(crate) type Nested = BTreeMap<String, Vec<Part<'static>>>;

/// Whether a part of this type holds content of its own. A URL-encoded field has no place to
/// name a boundary.
pub(super) fn holds_content(media: &Media, multipart: bool) -> bool {
    media.row() == media::Row::Form || multipart && media.kind() == "multipart"
}

/// The index a key of `partMedia` or `filename` names, in decimal digits.
fn index(key: &str) -> Option<usize> {
    let digits = key.bytes().all(|b| b.is_ascii_digit()) && (key == "0" || !key.starts_with('0'));
    // An index past every address has no entry of its own.
    (digits && !key.is_empty()).then(|| key.parse().unwrap_or(usize::MAX))
}

impl<'a> Form<'a> {
    /// Whether the Encoding Objects stand at positions, which `partMedia` then names.
    pub(crate) fn positional(self) -> bool {
        self.prefix.is_some() || self.item.is_some()
    }
    /// Whether a pull describes the body as an array: its parts have no names, or its
    /// declarations describe positions and its schema no object.
    pub(super) fn takes_list(self, multipart: bool) -> bool {
        self.unnamed
            || self.openapi32
                && multipart
                && (self.positional() || self.item_schema.is_some() || excludes_object(self))
                && !self.schema.is_some_and(describes_object)
    }
    /// The Encoding Objects at positions, each by the key of `partMedia` that names it.
    pub(super) fn entries(self) -> Vec<(String, Value)> {
        let prefix = self.prefix.and_then(Value::elements).into_iter().flatten();
        prefix
            .enumerate()
            .map(|(index, entry)| (index.to_string(), entry))
            .chain(self.item.map(|entry| ("*".to_owned(), entry.clone())))
            .collect()
    }
    /// The Encoding Object that a key of `partMedia` names.
    pub(super) fn keyed(self, key: &str) -> Option<Value> {
        if !self.positional() {
            return self.encoding.and_then(|entries| entries.get(key));
        }
        match key {
            "*" => self.item.cloned(),
            _ => self.at(index(key)?).map(|(entry, _)| entry),
        }
    }
    /// The Encoding Object at a position, and whether it is the one for every later item.
    fn at(self, index: usize) -> Option<(Value, bool)> {
        let own = self.prefix.and_then(|entries| entries.at(index));
        own.map(|entry| (entry, false))
            .or_else(|| Some((self.item?.clone(), true)))
    }
    /// The Encoding Object at a position and the binding's choice for it, with its key: the
    /// index, or `"*"` where `itemEncoding` applies and no key is that index.
    fn position(self, index: usize) -> Position<'a> {
        let key = index.to_string();
        let Some((entry, rest)) = self.at(index) else {
            return Position {
                entry: None,
                choice: None,
                key,
            };
        };
        let own = part_choice(self.part_media, &key);
        let rest = part_choice(self.part_media, "*").filter(|_| rest && own.is_none());
        Position {
            entry: Some(entry),
            choice: own.or(rest),
            key: rest.map_or(key, |_| "*".into()),
        }
    }
}

/// What describes one part.
struct Position<'a> {
    entry: Option<Value>,
    choice: Option<MediaChoice<'a>>,
    /// The key of `partMedia` that names it.
    key: String,
}

/// Where a part's value stands in the content of its level.
#[derive(Clone, Copy)]
enum Place<'a> {
    /// The item at this index, or its one member under a name.
    Item(usize, Option<&'a str>),
    /// A form's member, or the item at this index of an array given to it.
    Member(&'a str, Option<usize>),
}
impl Place<'_> {
    /// The steps to the value from the body, whose level starts at `steps`.
    fn steps(self, steps: &[Step]) -> Vec<Step> {
        let member = |name: &str| Step::Member(name.to_owned());
        let (first, second) = match self {
            Self::Item(index, name) => (Step::Item(index), name.map(member)),
            Self::Member(name, item) => (member(name), item.map(Step::Item)),
        };
        steps.iter().cloned().chain([first]).chain(second).collect()
    }
}

/// Refuse positional Encoding Objects that no list can use.
pub(crate) fn check_entries(form: Form<'_>) -> Result<(), ValueProblem> {
    if let Some(prefix) = form.prefix.filter(|p| p.kind() != ValueKind::Array) {
        let at = crate::Remedy::description(prefix.location().pointer);
        return Err(ValueProblem::from(MALFORMED_PREFIX).with_remedy(at));
    }
    let rules = form.rules(true);
    (form.entries().iter()).try_for_each(|(_, entry)| check_entry(entry, rules))
}

/// What a pull describes of a body that is an array of parts.
pub(super) fn projection(form: Form<'_>) -> Result<FormProjection, ProjectionProblem> {
    if excludes(form, ValueKind::Array) {
        let why = "its schema admits no array (OA32-042)";
        return Err(ProjectionProblem::Body(why.into()));
    }
    check_entries(form).map_err(|why| ProjectionProblem::Body(why.message))?;
    let rules = form.rules(true);
    let mut out = FormProjection {
        list: true,
        unnamed: headed(form, true),
        ..Default::default()
    };
    for (key, entry) in form.entries() {
        if part_choice(form.part_media, &key).is_some_and(|choice| choice.media().is_some()) {
            continue;
        }
        if let Some(choice) = first_part_media(&key, Some(&entry), rules) {
            out.choices.push(choice);
        } else if range_only_encoding(&key, &entry, rules) {
            out.missing_part_media.push(key);
        }
    }
    Ok(out)
}

/// Parts without names whose Encoding Object declares headers, for a pull to say so.
pub(crate) struct Headed {
    /// A JSON Pointer into the body that names the first of them. A `*` in place of a name stands
    /// for any name.
    pub at: String,
    /// Whether the Encoding Object describes further parts too.
    more: bool,
    /// Each header with its Header Object or the reference to one.
    pub headers: Vec<(String, Value)>,
}
impl Headed {
    fn new(at: String, more: bool, entry: &Value) -> Option<Self> {
        let declared = entry.get("headers")?;
        let mut headers: Vec<(String, Value)> = (declared.members()?)
            .filter(|(name, _)| !settled(name))
            .map(|(name, declaration)| (name.to_owned(), declaration))
            .collect();
        headers.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
        (!headers.is_empty()).then_some(Self { at, more, headers })
    }

    /// The slot of the member map that gives the first part its headers.
    pub fn slot(&self) -> String {
        let slot = format!("/input/{}", crate::binding::PART_HEADERS);
        if self.at.contains('*') {
            return slot;
        }
        format!("{slot}/{}", pointer_token(&self.at))
    }

    /// What a pull says of `headers`, which the parts declare. `member` is a free name for the
    /// operation's input member that would hold their values.
    pub fn message(&self, headers: &[&str], required: bool, member: &str) -> String {
        let names: Vec<_> = headers.iter().map(|name| quoted(name)).collect();
        let (at, member) = (quoted(&self.at), quoted(member));
        let (word, their, them) = match headers {
            [_] => ("header", "its value comes", "it"),
            _ => ("headers", "their values come", "them"),
        };
        let mut message = if required {
            format!(
                "The Encoding Object of the body's part at {at} requires the {word} {}, and {their} from the request. A call that sends the part without {them} is refused.",
                names.join(" and ")
            )
        } else {
            format!(
                "The Encoding Object of the body's part at {at} declares the {word} {}, and the part is sent without {them} unless the request gives a value.",
                names.join(" and ")
            )
        };
        message.push_str(&format!(
            " To send {them}, add the member {member}, an object from header name to value, to the operation's input, and \"partHeaders\": {{{at}: {member}}} beside \"body\" in the binding's input (OA32-043)."
        ));
        if self.at.contains('*') {
            message.push_str(" In place of * goes the name of the part.");
        }
        if self.more {
            message.push_str(" The same Encoding Object describes further parts, and each takes an entry of its own. Where their number changes from call to call, the binding's input can be a JSONata expression that writes the entries.");
        }
        message
    }
}

/// The parts without names, at both levels, whose Encoding Object declares headers.
pub(super) fn headed(form: Form<'_>, multipart: bool) -> Vec<Headed> {
    let rest = |form: Form<'_>| {
        form.prefix
            .and_then(Value::elements)
            .map_or(0, |p| p.count())
    };
    let place = |form: Form<'_>, key: &str| match key {
        "*" => rest(form).to_string(),
        _ => key.to_owned(),
    };
    let mut found = Vec::new();
    let list = form.takes_list(multipart);
    let entries = if list {
        form.entries()
    } else {
        let members = form.encoding.and_then(Value::members).into_iter().flatten();
        members
            .map(|(name, entry)| (name.to_owned(), entry))
            .collect()
    };
    for (key, entry) in entries {
        // An array given to a member is one part for each of its items.
        let (at, more) = match (list, form.unnamed) {
            (true, true) => (format!("/{}", place(form, &key)), key == "*"),
            (true, false) => (format!("/{}/*", place(form, &key)), key == "*"),
            (false, _) => (format!("/{}/0", pointer_token(&key)), true),
        };
        if form.unnamed {
            found.extend(Headed::new(at.clone(), more, &entry));
        }
        let choice = part_choice(form.part_media, &key);
        let Some(media) = one_type(Some(&entry), choice).filter(|media| !media.range()) else {
            continue;
        };
        if !holds_content(&media, multipart)
            || form.rules(multipart).styled(Some(&entry)) && !form.unnamed
        {
            continue;
        }
        let inner = Inner::of(Some(&entry));
        let inner = inner.form(&media, None);
        for (key, entry) in inner.entries().into_iter().filter(|_| inner.unnamed) {
            let at = format!("{at}/{}", place(inner, &key));
            found.extend(Headed::new(at, more || key == "*", &entry));
        }
    }
    found
}

/// The declarations inside an Encoding Object of nested content.
struct Inner([Option<Value>; 3]);
impl Inner {
    fn of(entry: Option<&Value>) -> Self {
        Self(["encoding", "prefixEncoding", "itemEncoding"].map(|key| entry?.get(key)))
    }
    /// The nested content under `media`, as the Media Type Object of a body of that type.
    fn form<'a>(&'a self, media: &Media, choices: Option<JsonRef<'a>>) -> Form<'a> {
        let [encoding, prefix, item] = &self.0;
        let multipart = media.kind() == "multipart";
        let positions = |entries: &'_ Option<Value>| multipart && entries.is_some();
        Form {
            encoding: encoding.as_ref(),
            prefix: prefix.as_ref().filter(|_| positions(prefix)),
            item: item.as_ref().filter(|_| positions(item)),
            part_media: choices,
            openapi32: true,
            unnamed: multipart && !media.is("multipart", "form-data"),
            ..Default::default()
        }
    }
}

/// Check the object form of a choice against the member or position it is for (OA32-030).
/// `types` is that entry's `contentType` list. The error completes a sentence that names the
/// choice.
pub(super) fn check_nested(
    entry: Option<&Value>,
    choice: &MediaChoice<'_>,
    types: &[&str],
    rules: Rules,
) -> Result<(), Message> {
    let empty = |choices: Option<JsonRef<'_>>| {
        choices.is_some_and(|choices| choices.members().is_some_and(|m| m.len() == 0))
    };
    if empty(choice.parts()) || empty(choice.formats()) {
        return Err("holds a partMedia or arrayFormat without an entry (OA32-030).".into());
    }
    let media = choice.media();
    if media.is_some() && !needs_part_media(types) {
        return Err(
            "names a media type, and the contentType is no list or range (OA32-030).".into(),
        );
    }
    let candidates = match &media {
        Some(media) => vec![&**media],
        None => types.to_vec(),
    };
    // Without a chosen type, a range that covers nested content leaves the choice open.
    let holds = candidates
        .into_iter()
        .filter_map(Media::parse)
        .find(|media| {
            holds_content(media, rules.multipart)
                || media.range()
                    && (matches!(media.essence(), "*/*" | "application/*")
                        || rules.multipart && media.kind() == "multipart")
        });
    let Some(holds) = holds else {
        return Err("is an object, and that part holds no nested content (OA32-030).".into());
    };
    let inner = Inner::of(entry);
    let form = inner.form(&holds, choice.parts());
    for (name, choice) in part_entries(choice.parts()) {
        check_part_media(form, holds.kind() == "multipart", &name, &choice)?;
    }
    Ok(())
}

/// How the parts of one body are made: the headers a request gives them, and the bounds.
pub(crate) struct Maker<'a> {
    headers: BTreeMap<&'a str, &'a PartHeader<'a>>,
    given: &'a PartHeaders<'a>,
    /// The keys of `headers` that named an unnamed part.
    used: BTreeSet<String>,
    /// The parts made at both levels, which the client counts too.
    parts: usize,
    /// The parts among them whose content is a sequence, which only the adapter writes.
    sequences: usize,
    /// What is left for reading schemas.
    work: SchemaWork,
    /// The request's body, in which a pointer names the value of a part.
    body: JsonRef<'a>,
    document: &'a Document,
    limits: &'a Limits,
    /// What the client counts of the values given to it.
    pub totals: Totals,
}

/// The declarations and choices of the parts or fields at one level.
struct Level<'a> {
    form: Form<'a>,
    multipart: bool,
    nested: bool,
    /// Where the binding data chooses for this level.
    choices: String,
    /// The schemas of the body and of each of its items, and the steps from there to the content
    /// of this level.
    described: [Option<&'a Value>; 2],
    steps: Vec<Step>,
}
impl Level<'_> {
    /// The member or position named `key`, with what to change where it needs a choice.
    fn unchosen(&self, key: &str) -> ValueProblem {
        let at = format!("{}/{}", self.choices, pointer_token(key));
        ValueProblem::from(PART_MEDIA_REQUIRED)
            .with_remedy(crate::Remedy::binding_data(at).stated())
    }
}

const ONE_MEMBER: &str = "each item of form data given as an array is an object with exactly one member, the part's name and value (OA32-042)";
const MALFORMED_PREFIX: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "its prefixEncoding is not an array (OA32-042)",
);
const EMPTY: &str = "multipart content has at least one part (OA32-042)";
const NESTED_TWICE: FormProblem = FormProblem::new(
    RefusalClass::Excluded,
    "nested content holds nested content, and the kind sends one level (OA32-030)",
);
pub(super) const NESTED_BOUNDARY: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "its contentType carries a boundary, which only the sender can choose (OA31-035)",
);
const UNREAD_TEXT: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "its media type is text by its charset, which the client does not write for a part",
);
const UNCODED: &str = "its media type holds nested content or a sequence of items, for which a string is sent only where its schema or its transfer header declares a coding (OA32-030, OA32-041, OA31-084)";
const TRANSFER: &str = "content-transfer-encoding";
const OPEN_CODING: &str = "its Encoding Object requires a Content-Transfer-Encoding and lists several codings for it without 7bit (OA32-026)";
/// Why a string is not sent where a limit, which `stopped` names, ended the search for its coding.
pub(super) fn unread_coding(stopped: &crate::Error) -> ValueProblem {
    let setting = stopped.setting();
    let limit = setting.unwrap_or("this implementation");
    ValueProblem {
        class: Some(RefusalClass::NotSupported),
        limit: setting,
        ..message!(
            "which coding its schemas declare takes more reading than {} allows",
            Message::from(limit)
        )
        .into()
    }
}
const TEXT_CHARSET: FormProblem = FormProblem::new(RefusalClass::NotSupported, PART_CHARSET);

/// Refuse text that its media type cannot carry (OA31-074). RFC 7578 gives form data UTF-8. An
/// unnamed part names what it is written in, as the client does for the types it can label.
fn check_text(media: &Media, text: Option<&str>, unnamed: bool) -> Result<(), ValueProblem> {
    let utf8 = !unnamed || crate::content::unlabelled_utf8(media);
    let charset = media.parameter("charset");
    let ascii = text.is_none_or(str::is_ascii);
    if let Some(why) = crate::content::charset(charset, ascii, utf8) {
        return Err(why);
    }
    if charset.is_some_and(|charset| charset != "utf-8") && !ascii_text(media) {
        return Err(TEXT_CHARSET.into());
    }
    if text.is_some() && media.kind() != "text" {
        return Err(UNREAD_TEXT.into());
    }
    match text.filter(|_| unnamed) {
        Some(text) => {
            crate::content::xml_conflict(media, text).map_or(Ok(()), |why| Err(why.into()))
        }
        None => Ok(()),
    }
}
const AMBIGUOUS: &str = "which its Encoding Object declares twice, compared ignoring case";

impl<'a> Maker<'a> {
    pub fn new(
        body: JsonRef<'a>,
        headers: &'a PartHeaders<'a>,
        document: &'a Document,
        limits: &'a Limits,
    ) -> Self {
        Self {
            headers: (headers.given.iter().map(|header| (&*header.at, header))).collect(),
            given: headers,
            used: BTreeSet::new(),
            parts: 0,
            sequences: 0,
            work: SchemaWork::new(limits),
            body,
            document,
            limits,
            totals: Totals::default(),
        }
    }

    /// Refuse a header for anything but an unnamed part of the body (OA32-043).
    pub fn finish(&self) -> Result<(), Unsendable> {
        match (self.headers.values()).find(|h| !self.used.contains(&*h.at)) {
            None => Ok(()),
            Some(unused) => Err(Unsendable::body(unused.unplaced())),
        }
    }

    /// The parts of a body that is an array (OA32-042).
    pub fn list(&mut self, form: Form<'_>) -> Result<List, Unsendable> {
        check_entries(form).map_err(Unsendable::body)?;
        let items = self.body.elements().ok_or_else(|| {
            Unsendable::body(
                "content of unnamed parts takes an array, one item for each (OA32-042)",
            )
        })?;
        let mut values = Vec::new();
        for (index, item) in items.enumerate() {
            if index == self.limits.form_parts {
                return Err(Unsendable::body(self.too_many()));
            }
            let value = canonical_field(item, self.limits)
                .map_err(|why| Unsendable::member(&index.to_string(), why))?;
            self.totals.value(&value);
            values.push(value);
        }
        if values.is_empty() {
            return Err(Unsendable::body(EMPTY));
        }
        let level = Level {
            form,
            multipart: true,
            nested: false,
            choices: format!("/{PART_MEDIA}"),
            described: [form.authored, form.item_schema],
            steps: Vec::new(),
        };
        let failed =
            |(index, why): (usize, ValueProblem)| Unsendable::member(&index.to_string(), why);
        if form.unnamed {
            return (self.unnamed("", values, &level).map(List::Unnamed)).map_err(failed);
        }
        check_charsets(&values, form)?;
        (self.items("", values, &level).map(List::FormData)).map_err(failed)
    }

    fn unnamed(
        &mut self,
        at: &str,
        values: Vec<Value>,
        level: &Level<'_>,
    ) -> Result<Vec<Part<'static>>, (usize, ValueProblem)> {
        let mut parts = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            let at = format!("{at}/{index}");
            let position = level.form.position(index);
            let part = self
                .part(&at, value, &position, level, Place::Item(index, None))
                .and_then(|part| self.headed(part, &at, position.entry.as_ref()))
                .map_err(|why| (index, why))?;
            parts.push(part);
        }
        Ok(parts)
    }

    /// The parts of form data given as an array, in its order. Only a body names files.
    fn items(
        &mut self,
        at: &str,
        values: Vec<Value>,
        level: &Level<'_>,
    ) -> Result<Vec<FormField<'static>>, (usize, ValueProblem)> {
        let mut fields = Vec::with_capacity(values.len());
        for (index, item) in values.iter().enumerate() {
            let failed = |why: ValueProblem| (index, why);
            let (name, value) = only_member(item).ok_or_else(|| failed(ONE_MEMBER.into()))?;
            if !part_name(name) {
                return Err(failed(part_name_problem(name)));
            }
            let position = level.form.position(index);
            let at = format!("{at}/{index}/{}", pointer_token(name));
            let place = Place::Item(index, Some(name));
            let part = (self.part(&at, value, &position, level, place)).map_err(failed)?;
            let names = level.form.file_names;
            let given = names.and_then(|names| names.get(&index.to_string()));
            let part = match given.map(|name| &name.given) {
                Some(Names::One(given)) => part.filename(given.to_owned()),
                _ => part,
            };
            fields.push(FormField::part(name.to_owned(), part).named_properties());
        }
        Ok(fields)
    }

    /// The parts of a named member whose nested content needs more than its value: one, or one
    /// for each item of an array.
    pub fn member(
        &mut self,
        name: &str,
        value: &Value,
        form: Form<'_>,
        multipart: bool,
    ) -> Result<Option<Vec<Part<'static>>>, ValueProblem> {
        let at = format!("/{}", pointer_token(name));
        let choice = part_choice(form.part_media, name);
        let entry = form.encoding.and_then(|entries| entries.get(name));
        let detailed = self.detailed(&at, choice);
        let media = one_type(entry.as_ref(), choice);
        let sequence = media.as_ref().is_some_and(sequence);
        let nests = (media.as_ref()).is_some_and(|media| holds_content(media, multipart));
        if form.rules(multipart).styled(entry.as_ref()) || !detailed && !nests && !sequence {
            return Ok(None);
        }
        let level = Level {
            form,
            multipart,
            nested: false,
            choices: format!("/{PART_MEDIA}"),
            described: [form.authored, form.item_schema],
            steps: Vec::new(),
        };
        if sequence {
            self.sequence_field(name, value, entry.as_ref(), &level)?;
            return Ok(None);
        }
        // Content that needs no more than its value is checked here and goes as that value.
        let before = self.sequences;
        let position = Position {
            entry,
            choice,
            key: name.to_owned(),
        };
        let parts = self.each(&at, value, &position, &level)?;
        Ok((detailed || self.sequences != before).then_some(parts))
    }

    /// Refuse a value that is no array for a named field whose type is a sequence of items
    /// (OA32-041). An array for the member makes a field of each item (OA32-019). A string whose
    /// schema says that it is encoded is its own text.
    fn sequence_field(
        &mut self,
        name: &str,
        value: &Value,
        entry: Option<&Value>,
        level: &Level<'_>,
    ) -> Result<(), ValueProblem> {
        let mut check = |value: &Value, item| match value.kind() {
            ValueKind::Null => Ok(()),
            ValueKind::String if self.coded(level, Place::Member(name, item), entry)? => Ok(()),
            kind => Err(sequence_field(kind == ValueKind::Array)),
        };
        match value.elements() {
            Some(items) => {
                (items.enumerate()).try_for_each(|(index, item)| check(&item, Some(index)))
            }
            None => check(value, None),
        }
    }

    /// Whether nested content in the value at `at` needs more than the value itself.
    fn detailed(&self, at: &str, choice: Option<MediaChoice<'_>>) -> bool {
        choice.is_some_and(|choice| choice.nested()) || self.inside(at)
    }

    /// Whether the request gives a header to a part inside the value at `at`.
    fn inside(&self, at: &str) -> bool {
        let first = format!("{at}/");
        (self.headers.range(&*first..).next()).is_some_and(|(at, _)| at.starts_with(&first))
    }

    fn too_many(&self) -> ValueProblem {
        crate::content::past("limits.form_parts", self.limits.form_parts)
    }

    /// The parts of a named member: one, or one for each item of an array.
    fn each(
        &mut self,
        at: &str,
        value: &Value,
        member: &Position<'_>,
        level: &Level<'_>,
    ) -> Result<Vec<Part<'static>>, ValueProblem> {
        let place = |item| Place::Member(&member.key, item);
        let Some(items) = value.elements() else {
            let part = self.part(at, value.clone(), member, level, place(None))?;
            return Ok(vec![part]);
        };
        items
            .enumerate()
            .map(|(index, item)| {
                self.part(
                    &format!("{at}/{index}"),
                    item,
                    member,
                    level,
                    place(Some(index)),
                )
            })
            .collect()
    }

    /// Whether a string at `place`, which `entry` describes, is encoded text.
    fn coded(
        &mut self,
        level: &Level<'_>,
        place: Place<'_>,
        entry: Option<&Value>,
    ) -> Result<bool, ValueProblem> {
        let cancellation = Default::default();
        let reader = reader(self.document, self.limits, &cancellation);
        // A URL-encoded field has no header to name a coding.
        let part = entry.filter(|_| level.multipart);
        let steps = place.steps(&level.steps);
        let read = reader.coded(level.described, &steps, part, &mut self.work);
        read.map_err(|stopped| unread_coding(&stopped))
    }

    /// One part with the media type chosen for it, and its nested content where that holds a
    /// choice or a header.
    fn part(
        &mut self,
        at: &str,
        value: Value,
        position: &Position<'_>,
        level: &Level<'_>,
        place: Place<'_>,
    ) -> Result<Part<'static>, ValueProblem> {
        let (entry, choice, key) = (position.entry.as_ref(), position.choice, &*position.key);
        if !level.form.unnamed && level.form.rules(level.multipart).styled(entry) {
            return Ok(Part::value(value));
        }
        self.parts += 1;
        if self.parts > self.limits.form_parts {
            return Err(self.too_many());
        }
        let declared = entry.and_then(|entry| entry.get("contentType"));
        let types = match &declared {
            Some(declared) => media::list(declared.as_str().ok_or(MALFORMED_CONTENT_TYPE)?),
            None => Vec::new(),
        };
        let chosen = choice.and_then(|choice| choice.media());
        let sent = match (&chosen, types.as_slice()) {
            (Some(chosen), _) => Some(&**chosen),
            (None, types) if choice_required(types, level.multipart) => {
                return Err(level.unchosen(key));
            }
            (None, types) => types.first().copied(),
        };
        let media = match sent {
            Some(text) => Some(Media::parse(text).ok_or(MALFORMED_CONTENT_TYPE)?),
            None => None,
        };
        let framing = media.as_ref().and_then(Framing::of);
        let nests = (media.as_ref()).is_some_and(|media| holds_content(media, level.multipart));
        let string = value.kind() == ValueKind::String;
        // Only a string whose schema says that it is encoded is not read, but sent as its own
        // text, which the client does.
        let coded = string && (nests || framing.is_some()) && self.coded(level, place, entry)?;
        if string && (nests || framing.is_some()) && !coded {
            return Err(UNCODED.into());
        }
        let part = match &media {
            Some(media) if nests && !coded && value.kind() != ValueKind::Null => {
                if media.parameter("boundary").is_some() {
                    return Err(NESTED_BOUNDARY.into());
                }
                if level.nested {
                    return Err(NESTED_TWICE.into());
                }
                self.content(at, value, media, position, level, place)?
            }
            Some(media)
                if !coded
                    && value.kind() != ValueKind::Null
                    && let Some(framing) = framing =>
            {
                let given = (self.body.at(at)).expect("the pointer names a value of the body");
                let limit = ("limits.body_bytes", self.limits.body_bytes);
                let label = media.parameter("charset");
                let text = sequence::write(given, framing, label, self.limits, limit.1, limit)?;
                self.sequences += 1;
                Part::bytes(Arc::<[u8]>::from(text.into_bytes()))
            }
            Some(media) => {
                if media.row() == media::Row::Text && value.kind() != ValueKind::Null {
                    check_text(media, value.as_str(), level.form.unnamed)?;
                }
                Part::value(value)
            }
            None => Part::value(value),
        };
        Ok(match chosen {
            Some(chosen) => part.media_type(chosen.into_owned()),
            None => part,
        })
    }

    /// Nested content as a body of its type is written (OA32-030).
    fn content(
        &mut self,
        at: &str,
        value: Value,
        media: &Media,
        position: &Position<'_>,
        outer: &Level<'_>,
        place: Place<'_>,
    ) -> Result<Part<'static>, ValueProblem> {
        let choice = position.choice;
        if choice.is_some_and(|choice| choice.formats().is_some()) {
            return Err(NESTED_FORM.into());
        }
        let inner = Inner::of(position.entry.as_ref());
        let level = Level {
            form: inner.form(media, choice.and_then(|choice| choice.parts())),
            multipart: media.kind() == "multipart",
            nested: true,
            choices: format!(
                "{}/{}/{PART_MEDIA}",
                outer.choices,
                pointer_token(&position.key)
            ),
            described: outer.described,
            steps: place.steps(&outer.steps),
        };
        let inside = |(index, why): (usize, ValueProblem)| ValueProblem {
            message: message!("its nested part {} cannot be sent: {}", index, why.message),
            ..why
        };
        if level.multipart
            && let Some(items) = value.elements()
        {
            let items: Vec<_> = items.collect();
            if items.is_empty() {
                return Err(EMPTY.into());
            }
            return if level.form.unnamed {
                let parts = self.unnamed(at, items, &level).map_err(inside)?;
                Ok(Part::multipart(parts))
            } else {
                check_charsets(&items, level.form).map_err(|why| why.reason)?;
                let fields = self.items(at, items, &level).map_err(inside)?;
                Ok(Part::form_items(fields))
            };
        }
        let takes = if level.form.unnamed {
            "an array"
        } else {
            "an object"
        };
        let members = (value.members().filter(|_| !level.form.unnamed)).ok_or_else(|| {
            message!(
                "nested {} content takes {} (OA32-030)",
                media.essence(),
                Message::from(takes)
            )
        })?;
        let mut fields = Vec::new();
        let before = self.sequences;
        for (name, value) in members {
            // As in a form body, a null is left out.
            if value.kind() == ValueKind::Null {
                continue;
            }
            if level.multipart && !part_name(name) {
                return Err(part_name_problem(name));
            }
            let entry = level.form.encoding.and_then(|entries| entries.get(name));
            let own = part_choice(level.form.part_media, name)
                .filter(|_| level.form.takes_choice(name, level.multipart));
            let at = format!("{at}/{}", pointer_token(name));
            let made = self.sequences;
            let position = Position {
                entry,
                choice: own,
                key: name.to_owned(),
            };
            let mut parts = self.each(&at, &value, &position, &level)?;
            let field = match own {
                None if self.sequences == made => FormField::exact(name.to_owned(), value),
                _ => {
                    if value.kind() == ValueKind::Array {
                        FormField::owned_parts(name.to_owned(), parts)
                    } else {
                        FormField::part(name.to_owned(), parts.remove(0))
                    }
                }
            };
            fields.push(field.named_properties());
        }
        if !self.detailed(at, choice) && self.sequences == before {
            return Ok(Part::value(value));
        }
        Ok(Part::form_fields(fields))
    }

    /// Refuse a part whose Encoding Object requires a transfer coding and leaves open which one
    /// (OA32-026), whatever its schemas declare.
    fn check_transfer(&mut self, declaration: &Value) -> Result<(), ValueProblem> {
        let cancellation = Default::default();
        let reader = reader(self.document, self.limits, &cancellation);
        match reader.transfer(declaration, &mut self.work) {
            Ok(transfer) if transfer.open() => Err(ValueProblem::excluded(OPEN_CODING)
                .with_remedy(crate::Remedy::description(declaration.location().pointer))),
            Ok(_) => Ok(()),
            Err(stopped) => Err(unread_coding(&stopped)),
        }
    }

    /// An unnamed part with the values given for the headers its Encoding Object declares, in
    /// the order of the declared names (OA32-043).
    fn headed(
        &mut self,
        mut part: Part<'static>,
        at: &str,
        entry: Option<&Value>,
    ) -> Result<Part<'static>, ValueProblem> {
        let headers = entry.and_then(|entry| entry.get("headers"));
        let mut declared = Vec::new();
        if let Some(headers) = &headers {
            let members = headers.members().ok_or_else(|| {
                ValueProblem::from(MALFORMED_HEADERS)
                    .with_remedy(crate::Remedy::description(headers.location().pointer))
            })?;
            for (name, declaration) in members {
                if name.eq_ignore_ascii_case(TRANSFER) {
                    self.check_transfer(&declaration)?;
                }
                if !settled(name) {
                    declared.push((name, declaration));
                }
            }
        }
        declared.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
        let mut names = BTreeMap::<_, usize>::new();
        for (name, _) in &declared {
            *names.entry(name.to_ascii_lowercase()).or_default() += 1;
        }
        let twin = |name: &str| names.get(&name.to_ascii_lowercase()).copied().unwrap_or(0);
        let given = self.headers.get(at).copied();
        let mut values = BTreeMap::new();
        if let Some(given) = given {
            self.used.insert(at.to_owned());
            let members = (given.value.members())
                .ok_or_else(|| given.refused(None, "is not an object of header values"))?;
            for member in members {
                let name = member.name.as_str().ok_or(crate::request::SURROGATE)?;
                let refused = |why| given.refused(Some(&name), why);
                if settled(&name) {
                    return Err(refused("which the part's own content settles"));
                }
                match twin(&name) {
                    0 => return Err(refused("which its Encoding Object does not declare")),
                    1 => {}
                    // Every call of a binding whose constant names it meets this.
                    _ if given.constant => {
                        return Err(ValueProblem {
                            class: Some(RefusalClass::Unusable),
                            ..refused(AMBIGUOUS)
                        });
                    }
                    _ => return Err(refused(AMBIGUOUS)),
                }
                if (values.insert(name.to_ascii_lowercase(), member.value)).is_some() {
                    return Err(refused("which it gives twice, compared ignoring case"));
                }
            }
        }
        for (name, declaration) in &declared {
            let described = || crate::Remedy::description(declaration.location().pointer);
            let supplied = values.remove(&name.to_ascii_lowercase());
            let object =
                crate::analysis::resolved(self.document, declaration, ReferenceKind::Header);
            let object = match object {
                Ok(object) => object,
                // One that does not resolve requires nothing, as for a named part.
                Err(_) if supplied.is_none() => continue,
                Err(_) => {
                    let why =
                        message!("the declaration of its header {:?} does not resolve", *name);
                    return Err(ValueProblem {
                        class: Some(RefusalClass::Unusable),
                        ..ValueProblem::from(why).with_remedy(described())
                    });
                }
            };
            let required = object.get("required").and_then(|r| r.as_bool()) == Some(true);
            if required && twin(name) > 1 {
                let why = message!(
                    "it requires the header {:?}, {}",
                    *name,
                    Message::from(AMBIGUOUS)
                );
                return Err(ValueProblem {
                    class: Some(RefusalClass::Unusable),
                    ..ValueProblem::from(why).with_remedy(described())
                });
            }
            let value = match (given, supplied) {
                (Some(given), Some(value)) => {
                    crate::request::part_header(value, &object, self.limits).map_err(|why| {
                        let remedy = given.remedy.clone().member(&pointer_token(name));
                        ValueProblem {
                            message: message!(
                                "its header {:?} cannot be sent: {}",
                                *name,
                                why.message
                            ),
                            ..why.with_remedy(remedy)
                        }
                    })?
                }
                _ => None,
            };
            if let Some(value) = value {
                self.totals.text(name.len());
                self.totals.value(&value);
                part = part.header((*name).to_owned(), value);
            } else if required {
                return Err(self.given.absent(at, name));
            }
        }
        Ok(part)
    }
}

/// A member's one or chosen type.
fn one_type(entry: Option<&Value>, choice: Option<MediaChoice<'_>>) -> Option<Media> {
    let declared = entry.and_then(|entry| entry.get("contentType"));
    let types = (declared.as_ref().and_then(Value::as_str)).map(media::list);
    let chosen = choice.and_then(|choice| choice.media());
    let sent = (chosen.as_deref()).or_else(|| types.as_deref()?.first().copied());
    sent.and_then(Media::parse)
}

/// The headers that a part's representation settles, which take no value.
fn settled(name: &str) -> bool {
    name.eq_ignore_ascii_case("content-type") || name.eq_ignore_ascii_case(TRANSFER)
}

/// A reader of the few schemas that say whether text is encoded. Its steps are bounded by the
/// work given to it.
pub(super) fn reader<'r>(
    document: &'r Document,
    limits: &'r Limits,
    cancellation: &'r dynamic_openapi_client::Cancellation,
) -> crate::form_schema::Reader<'r> {
    crate::form_schema::Reader {
        document,
        limits,
        control: &openbindings::NeverCancelled,
        cancellation,
        openapi30: false,
        openapi32: true,
    }
}

fn only_member(item: &Value) -> Option<(&str, Value)> {
    let mut members = item.members()?;
    let member = members.next()?;
    members.next().is_none().then_some(member)
}

/// The default charset that a list's `_charset_` parts name, and whether it is US-ASCII.
fn ascii_list(items: &[Value]) -> Result<bool, Unsendable> {
    let mut default: Option<String> = None;
    for (name, value) in items.iter().filter_map(only_member) {
        let Some(charset) = value.as_str().filter(|_| name == "_charset_") else {
            continue;
        };
        let charset = charset.to_ascii_lowercase();
        if !matches!(&*charset, "utf-8" | "us-ascii") {
            return Err(Unsendable::body(DEFAULT_CHARSET));
        }
        if default.as_ref().is_some_and(|other| *other != charset) {
            return Err(Unsendable::body(
                "its _charset_ parts name different charsets (OA31-074)",
            ));
        }
        default = Some(charset);
    }
    Ok(default.as_deref() == Some("us-ascii"))
}

/// Refuse what the `_charset_` parts of form data given as an array rule out (OA31-074).
fn check_charsets(items: &[Value], form: Form<'_>) -> Result<(), Unsendable> {
    if !ascii_list(items)? {
        return Ok(());
    }
    for (index, item) in items.iter().enumerate() {
        let Some((_, value)) = only_member(item) else {
            continue;
        };
        let Position { entry, choice, .. } = form.position(index);
        let wide = |value: &Value| value.as_str().is_some_and(|text| !text.is_ascii());
        let text = if form.rules(true).styled(entry.as_ref()) {
            wide(&value)
                || value
                    .elements()
                    .is_some_and(|mut items| items.any(|v| wide(&v)))
                || (value.members())
                    .is_some_and(|mut m| m.any(|(name, v)| !name.is_ascii() || wide(&v)))
        } else {
            let declared = entry.as_ref().and_then(|entry| entry.get("contentType"));
            let sent = (choice
                .and_then(|choice| choice.media())
                .map(Cow::into_owned))
            .or_else(|| declared?.as_str().map(str::to_owned));
            // Without a type of its own a string is text, or Base64, which is ASCII.
            let unlabelled = (sent.as_deref().and_then(Media::parse)).is_none_or(|media| {
                media.row() == media::Row::Text && media.parameter("charset").is_none()
            });
            unlabelled && wide(&value)
        };
        if text {
            return Err(Unsendable::member(&index.to_string(), MULTIPART_ASCII));
        }
    }
    Ok(())
}

/// [`check_file_names`] for form data given as an array, whose names are by the item's index.
pub(super) fn check_item_names(
    names: &FileNames,
    body: JsonRef<'_>,
    form: Form<'_>,
) -> Result<(), Stop> {
    let items: Vec<_> = body.elements().into_iter().flatten().collect();
    let ascii = items.iter().any(|item| {
        (item.get("_charset_").and_then(|charset| charset.as_str()))
            .is_some_and(|charset| charset.eq_ignore_ascii_case("us-ascii"))
    });
    for (key, name) in names.iter() {
        let position = index(key).filter(|index| *index < items.len());
        let why = match position {
            None => "the body has no item at that index",
            Some(_) if matches!(name.given, Names::Items(_)) => {
                "each item of the body is one part, which takes one string"
            }
            Some(index) if form.rules(true).styled(form.position(index).entry.as_ref()) => {
                STYLED_NAME
            }
            Some(_) if ascii && !name.ascii() => ASCII_NAME,
            Some(_) => continue,
        };
        return Err(name.refused(key, why));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_a_position_only_in_plain_decimal_digits() {
        for (key, at) in [
            ("0", Some(0)),
            ("12", Some(12)),
            ("99999999999999999999999", Some(usize::MAX)),
        ] {
            assert_eq!(index(key), at, "{key}");
        }
        for key in ["", "*", "00", "01", "-1", "+1", " 1", "1.0", "a"] {
            assert_eq!(index(key), None, "{key}");
        }
    }

    #[test]
    fn a_position_takes_its_own_entry_before_the_one_for_later_items() {
        let value = |text| Value::parse(text, Limits::default()).unwrap();
        let prefix = value(r#"[{"contentType":"a/a"}]"#);
        let item = value(r#"{"contentType":"b/b"}"#);
        let types =
            |form: Form<'_>, key| Some(form.keyed(key)?.get("contentType")?.as_str()?.to_owned());
        let both = Form {
            prefix: Some(&prefix),
            item: Some(&item),
            openapi32: true,
            ..Default::default()
        };
        assert_eq!(types(both, "0").as_deref(), Some("a/a"));
        assert_eq!(types(both, "1").as_deref(), Some("b/b"));
        assert_eq!(types(both, "*").as_deref(), Some("b/b"));
        assert_eq!(types(both, "a"), None);
        let prefix = Form { item: None, ..both };
        assert_eq!((types(prefix, "1"), types(prefix, "*")), (None, None));
    }
}
