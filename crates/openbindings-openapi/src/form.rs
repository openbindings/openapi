//! Form request content: `application/x-www-form-urlencoded` and `multipart/form-data`.
//!
//! Each member of the body object is a field or part named by the member name, in
//! ascending order of the names' UTF-16 code units, a member's own fields or parts in their
//! order. A member whose Encoding Object sets `style`, `explode` or `allowReserved` takes
//! the style branch: it is serialized as a `query` parameter with those fields would be.
//! Each other member takes the media branch: its media type is its Encoding Object's
//! `contentType`, a binding's `partMedia` choice for a multipart list or range, or OAS's
//! default for its property schema. Its content is the value under the chosen type by the
//! content table. An array member is one field or part per
//! item, and a null member or item contributes nothing, whatever its media type.
//!
//! Content is written within the request limits as it is built: its octets within
//! `body_bytes`, its fields or parts within `form_parts` and names and media types within
//! `form_metadata_bytes`, and JSON members within `depth` levels.
//! A multipart body is also charged as the client charges what it frames ([`Charges`]):
//! the boundary lines and part headers within `body_bytes`, a binary part's `filename`
//! within `form_metadata_bytes`, the work of planning, scanning and writing it within
//! `form_work`, and the boundary it chooses within `boundary_attempts`. Past any of them
//! the body refuses, and nothing past the limit is built.
//!
//! In `application/x-www-form-urlencoded`, a style-branch member's names and values are
//! percent-encoded as in a query. A media-branch member's name and value take the URL
//! Standard's `application/x-www-form-urlencoded` serializer: a space as `+`, ASCII
//! alphanumerics and `*-._` as themselves, every other octet `%HH`, and a line break in a
//! text value sent as `%0D%0A`. A member or item whose schema declares `contentEncoding`,
//! whatever its `type`, is its own text even beside a `contentType`, never decoded
//! (OA31-085, ruling R3-13), and so is each item of an array value whose `items` declares
//! `contentEncoding`, whatever the property's `type` (ruling R3-12). An array value's items
//! take their coding from `items` alone: under a property schema that declares
//! `contentEncoding` and `items` that do not, they take the member's media type, octets
//! beside an octet `contentType` or under the default for a coded `string` (Q299).
//! Text under a declared `charset` other than UTF-8 or US-ASCII cannot be sent, and
//! US-ASCII text holds only ASCII. An unlabelled text part uses the multipart form's
//! `_charset_`, if supplied. Otherwise unlabelled form text uses UTF-8 (OA31-074).
//!
//! In `multipart/form-data`, each media-branch field is a part carrying its media type,
//! with the file name the request gives it (OA31-136), or `filename="blob"` when that media
//! type falls in the content table's last row; the client frames the parts and chooses a
//! boundary that occurs in none of them. Under OAS's
//! default the client chooses a part's media type itself, so it is given the part's value,
//! and a part whose media type it would choose otherwise than the kinds cannot be sent
//! here (see [`client_media`]). Nor can a media-branch member whose body schema, or whose
//! own part schema, the client cannot read ([`composed`], [`indexed`]). Each pair a
//! style-branch member emits is a part carrying its name and the value's octets, with no
//! `Content-Type` and no percent-encoding: the adapter checks and charges the pairs, and the
//! client serializes the member's value into them. A part name that is not ASCII, or holds
//! `"`, `\`, or a control character, and a part whose schema, the member's property schema
//! or, for a member whose value is an array, its `items`, declares a coding other than `7bit`, `8bit` or `binary`
//! in either branch (OA31-084, rulings R3-10 to R3-12), cannot be
//! sent. Identity-coded parts carry the decoded octets of canonical Base64. Another header
//! that an Encoding Object declares is left out, also when it is required (OA31-083).
//!
//! A `contentType` that is not a media type, or holds CR or LF, makes the request body
//! unusable. Under the 3.1 and 3.2 kinds the form reader also checks the
//! effective dialect of the resources needed for serialization. Both the reader
//! and the multipart index use the client's dialect support (OA31-079, OA32-020).
//! [`crate::form_schema`] resolves static
//! references in the Media Type schema, its named properties and their items. Unreadable
//! references and 3.1 dynamic references retain their pre-send refusal. A 3.0 member's
//! unresolved reference affects that member alone (OA30-017).
//!
//! Under the 3.0 kind the same rules apply with OAS 3.0.4's differences (OA30-014 to
//! OA30-020): in `multipart/form-data` an Encoding Object's `style`, `explode` and
//! `allowReserved` are ignored, so every member takes the media branch; a member's default
//! media type is keyed on its Schema Object's one `type` name and `format` (`binary` and
//! `byte` are octets), a schema without one following the value; a list of type names on a
//! multipart member gives no default, so only its `contentType` can type its part, and the
//! adapter frames the body ([`crate::form_schema`]); a member whose schema
//! declares `format: byte`, whatever its `type`, is sent as its own text in form-urlencoded
//! content, whatever its `contentType`, as is each item of an array value whose `items`
//! declares it, whatever the property's `type`, and a multipart part whose schema declares
//! `format: byte` cannot be sent (OA30-019, OA30-020, rulings R3-12 and R3-13), an array
//! value's items again taking their coding from `items` alone; and `contentEncoding`,
//! `jsonSchemaDialect` and `$schema` carry no meaning.
pub(crate) mod lists;
pub(crate) mod swagger;

use crate::{Message, RefusalClass};
use crate::{
    binding::{MediaChoice, QUERY_PART_MEDIA, part_choice, part_entries},
    content::{Unsendable, ValueProblem, past},
    form_schema::coding::{SchemaWork, Step},
    media::{self, Form, Media},
    request::{FileNames, Names},
    stop::{Stop, quoted},
};
use dynamic_openapi_client::{
    Document, Limits, PairEvent,
    exact::{Value, ValueKind},
    form::{FormField, Part, UrlEncoding},
    schema::SchemaProfile,
};
use openbindings::{JsonKind, JsonRef};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

/// The effective OA32-014 Media Type Object. The client owns wire schema
/// resolution. Pull uses the original schema and its resource for relocation.
pub(crate) struct WholeQuery {
    pub schema: Option<Value>,
    pub encoding: Option<Value>,
}

/// Whether a pull may take a member with a sequence type for encoded text: by the schemas of the
/// member and of its first item, and by the Encoding Object of its part.
#[derive(Clone, Copy)]
pub(crate) struct Coded {
    own: Read,
    items: Read,
    part: Read,
}
/// What a reading found, or the limit that ended it before it was known.
type Read = Result<bool, &'static str>;
impl Coded {
    fn says(self, array: bool, multipart: bool) -> Read {
        if multipart && self.part? {
            return Ok(true);
        }
        if array { self.items } else { self.own }
    }
}
pub(crate) type Codings = BTreeMap<String, Coded>;

/// The members of a 3.2 form whose `contentType` can be a sequence's. This is read before anybody
/// asks for the form, so a limit leaves the coding of its member unknown and ends nothing else.
pub(crate) fn codings(
    schema: Option<&Value>,
    encoding: Option<&Value>,
    reader: &crate::form_schema::Reader<'_>,
) -> Result<Codings, crate::Error> {
    let mut work = SchemaWork::new(reader.limits);
    let mut codings = Codings::new();
    for (name, entry) in encoding.and_then(Value::members).into_iter().flatten() {
        let declared = entry.get("contentType");
        let sequence = (declared.as_ref().and_then(Value::as_str)).is_some_and(|declared| {
            (media::list(declared).into_iter().filter_map(Media::parse))
                .any(|media| media.range() || sequence(&media))
        });
        if !sequence {
            continue;
        }
        let known = |read: Result<bool, crate::Error>| match read {
            Ok(coded) => Ok(Ok(coded)),
            Err(stopped) => stopped.setting().map(Err).ok_or(stopped),
        };
        let steps = [Step::Member(name.to_owned()), Step::Item(0)];
        let coding = Coded {
            own: known(reader.coded([schema, None], &steps[..1], None, &mut work))?,
            items: known(reader.coded([schema, None], &steps, None, &mut work))?,
            part: known(reader.declares_transfer(&entry, &mut work))?,
        };
        codings.insert(name.to_owned(), coding);
    }
    Ok(codings)
}

/// One coding budget and pattern cache per whole query, including
/// strings supplied after the direct fields have been checked.
pub(crate) struct QueryRead<'a> {
    reader: crate::form_schema::Reader<'a>,
    work: SchemaWork,
}

impl<'a> QueryRead<'a> {
    pub fn new(
        document: &'a Document,
        limits: &'a Limits,
        control: &'a dyn openbindings::WorkControl,
        cancellation: &'a dynamic_openapi_client::Cancellation,
    ) -> Self {
        Self {
            reader: crate::form_schema::Reader {
                control,
                ..lists::reader(document, limits, cancellation)
            },
            work: SchemaWork::new(limits),
        }
    }

    pub fn active(&self) -> Result<(), Stop> {
        if self.reader.control.is_cancelled() || self.reader.cancellation.is_cancelled() {
            return Err(openbindings_invocation::InvocationError::cancelled().into());
        }
        Ok(())
    }

    fn coded(&mut self, query: &WholeQuery, steps: &[Step]) -> Result<bool, crate::Error> {
        // Keep an applicable coding beside a dynamic reference on
        // the member or the particular item that contributes text.
        self.reader
            .nested_query_coded(query.schema.as_ref(), steps, &mut self.work)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum QueryShape {
    NestedForm,
    Multipart,
    Sequence,
    NeedsChoice,
}

impl WholeQuery {
    /// Only attribute an existing refusal to the missing boundary slot (OA32-030)
    /// when the client's location and the declared encoding identify the same
    /// multipart object. Leave schema resolution and other nesting to the client.
    pub fn multipart_object(
        &self,
        name: &str,
        at: &dynamic_openapi_client::diagnostics::Location,
    ) -> bool {
        // A direct object at each step rules out a coding from another applicable
        // schema, including a reference, composition or pattern property.
        fn direct_object(schema: &Value) -> bool {
            schema.get("type").as_ref().and_then(Value::as_str) == Some("object")
                && schema.members().is_some_and(|mut entries| {
                    entries.all(|(key, _)| {
                        matches!(
                            key,
                            "type"
                                | "properties"
                                | "required"
                                | "description"
                                | "title"
                                | "examples"
                                | "additionalProperties"
                        )
                    })
                })
        }
        let Some(entry) = self.encoding.as_ref().and_then(|e| e.get(name)) else {
            return false;
        };
        entry.location() == *at
            && entry
                .members()
                .is_some_and(|mut entries| entries.all(|(key, _)| key == "contentType"))
            && entry
                .get("contentType")
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|media| media.eq_ignore_ascii_case("multipart/form-data"))
            && self.schema.as_ref().is_some_and(|schema| {
                direct_object(schema)
                    && schema
                        .get("properties")
                        .and_then(|p| p.get(name))
                        .as_ref()
                        .is_some_and(direct_object)
            })
    }

    /// The same chosen or declared field representation applies whether
    /// a direct value or an elected key supplies it. Style has its own rules.
    fn shape(&self, name: &str, parts: Option<JsonRef<'_>>) -> Option<QueryShape> {
        let entry = self.encoding.as_ref()?.get(name)?;
        if self.view().rules(false).styled(Some(&entry)) {
            return None;
        }
        let chosen = part_choice(parts, name).and_then(|choice| choice.media());
        let declared = entry.get("contentType")?;
        // Equal byte writers do not imply equal admitted values. A list
        // of sequence types still needs an array. Combining a sequence
        // with a type accepting text does not choose that other type.
        let mut sequence_type = false;
        let mut nested = false;
        let mut multipart = false;
        let mut other = false;
        for text in media::list(chosen.as_deref().or(declared.as_str())?) {
            let sent = Media::parse(text)?;
            if sequence(&sent) {
                sequence_type = true;
            } else if url_form(&sent) {
                nested = true;
            } else if sent.kind() == "multipart" && sent.concrete() {
                // A key supplied later can look like valid Base64 for
                // another alternative. It cannot supply a boundary.
                multipart = true;
            } else {
                other = true;
            }
        }
        match (sequence_type, nested, multipart, other) {
            (false, false, false, _) => None,
            (true, false, false, false) => Some(QueryShape::Sequence),
            (false, true, false, false) => Some(QueryShape::NestedForm),
            (false, false, true, false) => Some(QueryShape::Multipart),
            _ => Some(QueryShape::NeedsChoice),
        }
    }

    pub(crate) fn sequence_field(&self, name: &str, parts: Option<JsonRef<'_>>) -> bool {
        matches!(self.shape(name, parts), Some(QueryShape::Sequence))
    }

    /// A concrete list of ordinary string writers. OA31-078 compares
    /// representations. OA31-085 makes even a JSON field carry the
    /// encoded text verbatim when its string has an applicable coding.
    pub fn same_string_writer(&self, name: &str, coded: bool) -> bool {
        let Some(entry) = self.encoding.as_ref().and_then(|e| e.get(name)) else {
            return false;
        };
        if self.view().rules(false).styled(Some(&entry)) {
            return false;
        }
        let Some(declared) = entry.get("contentType") else {
            return false;
        };
        let Some(text) = declared.as_str() else {
            return false;
        };
        let types = media::list(text);
        types.len() > 1
            && types.iter().all(|t| {
                Media::parse(t).is_some_and(|m| {
                    m.concrete()
                        && !m.defective()
                        && !m.sequential()
                        && !m.is("application", "linkset")
                        && m.kind() != "multipart"
                        && (matches!(m.row(), media::Row::Text | media::Row::Json)
                            || (coded && matches!(m.row(), media::Row::Other)))
                        && (m.row() == media::Row::Json
                            || m.parameter("charset").is_none_or(|s| s == "utf-8"))
                })
            })
            && (coded || !choice_required(&types, false))
    }

    /// A pull may not have proposed a choice for types on the same
    /// ordinary row. Check their framing here too, without inferring a
    /// selection from the supplied member.
    pub fn check_direct_choices(
        &self,
        value: JsonRef<'_>,
        parts: Option<JsonRef<'_>>,
        reading: &mut QueryRead<'_>,
    ) -> Result<(), Stop> {
        if let Some(entries) = self.encoding.as_ref().and_then(Value::members) {
            for (name, _) in entries {
                reading.active()?;
                // A null is left out of a form (OA31-080).
                if value.get(name).is_some_and(|v| v.kind() != JsonKind::Null)
                    && part_choice(parts, name).is_none_or(|choice| choice.media().is_none())
                {
                    self.check_open_choice(name, false, reading)?;
                }
            }
        }
        Ok(())
    }

    /// A key may arrive after parameter preparation. Never infer a
    /// selection from the key or from a sample value.
    pub fn check_open_choice(
        &self,
        name: &str,
        key: bool,
        reading: &mut QueryRead<'_>,
    ) -> Result<(), Stop> {
        let Some(entry) = self.encoding.as_ref().and_then(|e| e.get(name)) else {
            return Ok(());
        };
        if self.view().rules(false).styled(Some(&entry)) {
            return Ok(());
        }
        let Some(declared) = entry.get("contentType") else {
            return Ok(());
        };
        let Some(text) = declared.as_str() else {
            return Ok(());
        };
        let types = media::list(text);
        // A range cannot establish a concrete writer, even when every
        // admitted occurrence is encoded text (OA31-078).
        if types
            .iter()
            .any(|t| Media::parse(t).is_some_and(|m| m.range()))
        {
            if key {
                return Err(query_key_media_required(name, None));
            }
            let (message, remedy) = query_part_media_required(name);
            return Err(crate::stop::classified(
                "body-unsendable",
                message,
                RefusalClass::CannotBeSent,
                remedy,
            ));
        }
        let special = different_query_shapes(&types);
        let distinct_rows = choice_required(&types, false);
        if !special && !distinct_rows {
            return Ok(());
        }
        let ordinary = self.same_string_writer(name, true);
        // A scalar and each of the array items may have different
        // annotations. Compare whole-query representations before the key
        // can bypass the shape check on account of its own coding.
        if ordinary || special {
            use crate::form_schema::coding::QueryCoding;
            let coded =
                reading
                    .reader
                    .query_text_only(self.schema.as_ref(), name, &mut reading.work);
            reading.active()?;
            match coded {
                Ok(Some(QueryCoding::Encoded)) if key || !distinct_rows => return Ok(()),
                Ok(Some(QueryCoding::Encoded)) => return Err(unsupported_query_list(name, true)),
                Ok(Some(
                    QueryCoding::PlainString
                    | QueryCoding::IncludesPlainValues { plain_scalar: true },
                )) if key && ordinary && client_distinguishes_plain_key(&types) => {
                    return Err(query_key_media_required(name, None));
                }
                Ok(Some(QueryCoding::PlainString | QueryCoding::IncludesPlainValues { .. })) => (),
                Ok(None) => {
                    return Err(crate::stop::classified(
                        "body-unsendable",
                        message!(
                            "This client cannot encode the whole-query member {:?} because it cannot establish whether all admitted values have the same representation (OA31-078).",
                            name
                        ),
                        None,
                        crate::Remedy::implementation("whole-query field encoding").stated(),
                    ));
                }
                Err(error) => {
                    return Err(match error.refusal() {
                        Some(reason) => Stop::Refused(reason),
                        None => openbindings_invocation::InvocationError::cancelled().into(),
                    });
                }
            }
        } else if key {
            // Nested forms and sequence fields have their own shape checks.
            return Ok(());
        }
        let (message, remedy) = query_part_media_required(name);
        Err(crate::stop::classified(
            "body-unsendable",
            message,
            RefusalClass::CannotBeSent,
            remedy,
        ))
    }

    /// A speculative check across different logins. Only a known uncoded
    /// string proves this key would need a multipart boundary (OA32-026).
    /// A limit on reading an optional field cannot rule out the login.
    pub fn excludes_multipart_key(
        &self,
        name: &str,
        parts: Option<JsonRef<'_>>,
        reading: &mut QueryRead<'_>,
    ) -> Result<bool, Stop> {
        if part_choice(parts, name).is_some_and(|choice| choice.nested())
            || !matches!(self.shape(name, parts), Some(QueryShape::Multipart))
        {
            return Ok(false);
        }
        let coded = reading.coded(self, &[Step::Member(name.to_owned())]);
        reading.active()?;
        Ok(matches!(coded, Ok(false)))
    }

    /// A key supplies one string, never an array item. A declared
    /// contentEncoding lets that string stand for the encoded content.
    pub fn missing_shape(
        &self,
        name: &str,
        parts: Option<JsonRef<'_>>,
        reading: &mut QueryRead<'_>,
    ) -> Result<Option<QueryShape>, Stop> {
        let Some(shape) = self.shape(name, parts) else {
            return Ok(None);
        };
        let coded = reading.coded(self, &[Step::Member(name.to_owned())]);
        reading.active()?;
        match coded {
            Ok(coded) => Ok((!coded).then_some(shape)),
            Err(error) => Err(match error.refusal() {
                Some(reason) => Stop::Refused(reason),
                None => openbindings_invocation::InvocationError::cancelled().into(),
            }),
        }
    }

    /// The first member of `value` whose value its media type does not take, and why: a nested form
    /// is written from an object (OA32-030) and a sequence from an array (OA32-041). Only a string
    /// whose schema declares a `contentEncoding` is its own text.
    pub fn misgiven<'a>(
        &self,
        value: JsonRef<'a>,
        parts: Option<JsonRef<'_>>,
        reading: &mut QueryRead<'_>,
    ) -> Option<(Cow<'a, str>, ValueProblem)> {
        value.members()?.find_map(|member| {
            let name = member.name.as_str()?;
            let shape = self.shape(&name, parts)?;
            let mut refused = |value: JsonRef<'_>, item: Option<usize>| -> Option<ValueProblem> {
                let kind = value.kind();
                if kind == JsonKind::Null {
                    return None;
                }
                // The writer already has the media choice for a direct
                // multipart field and checks the boundary itself.
                if kind == JsonKind::String && !matches!(shape, QueryShape::Multipart) {
                    let steps: Vec<_> = [Step::Member(name.to_string())]
                        .into_iter()
                        .chain(item.map(Step::Item))
                        .collect();
                    match reading.coded(self, &steps) {
                        Ok(true) => return None,
                        Ok(false) => (),
                        Err(stopped) => return Some(lists::unread_coding(&stopped)),
                    }
                }
                match shape {
                    QueryShape::NeedsChoice => {
                        let (_, remedy) = query_part_media_required(&name);
                        Some(ValueProblem::from("its media alternatives do not agree on the required shape (OA31-078)").with_remedy(remedy))
                    }
                    QueryShape::Sequence if kind == JsonKind::Array => Some(
                        sequence_field(true).with_remedy(
                            crate::Remedy::implementation("a sequence of items in a named field").stated()
                        )
                    ),
                    QueryShape::Sequence => Some(sequence_field(false)),
                    QueryShape::NestedForm if kind == JsonKind::String => Some(FORM_STRING.into()),
                    QueryShape::NestedForm | QueryShape::Multipart => None,
                }
            };
            let why = match member.value.elements() {
                Some(given) => (given.enumerate()).find_map(|(at, item)| refused(item, Some(at))),
                None => refused(member.value, None),
            };
            Some((name.clone(), why?))
        })
    }

    pub fn view(&self) -> Form<'_> {
        Form {
            schema: self.schema.as_ref(),
            authored: self.schema.as_ref(),
            encoding: self.encoding.as_ref(),
            openapi32: true,
            whole_query: true,
            ..Default::default()
        }
    }

    /// The members whose `contentType` list or range leaves their type open, for which the
    /// binding's `parts` make no choice, each with the choice a pull makes where the
    /// declaration lists a concrete type. Named encodings also apply to pattern and additional
    /// properties in 3.2.
    pub fn open_members(
        &self,
        parts: Option<JsonRef<'_>>,
    ) -> impl Iterator<Item = (&str, Option<PartChoice>)> {
        let rules = self.view().rules(false);
        self.encoding
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten()
            .filter(move |(name, _)| {
                part_choice(parts, name).is_none_or(|choice| choice.media().is_none())
            })
            .filter_map(move |(name, entry)| {
                let choice = first_part_media(name, Some(&entry), rules);
                (choice.is_some() || range_only_encoding(name, &entry, rules))
                    .then_some((name, choice))
            })
    }
}

const FORM_STRING: &str = "it holds a nested form, which is written from an object, and its value is a string whose schema declares no contentEncoding (OA32-030)";
/// Why no value but encoded text is sent in a named field whose type is a sequence. The kind
/// writes such a field from an array (OA32-041), which `array` says the value is.
fn sequence_field(array: bool) -> ValueProblem {
    let why = "its media type is a sequence of items, which this implementation does not send in a named field (OA32-041). Leave the member out. An operation that requires it cannot be called here";
    ValueProblem {
        class: Some(if array {
            RefusalClass::NotSupported
        } else {
            RefusalClass::CannotBeSent
        }),
        ..ValueProblem::from(why).with_remedy(crate::Remedy::input("").stated())
    }
}

fn sequence(media: &Media) -> bool {
    crate::sequence::Framing::of(media).is_some()
}

fn url_form(media: &Media) -> bool {
    media.is("application", "x-www-form-urlencoded")
}

/// Form fields can share the same ordinary row but have different
/// framing. In particular, JSON Lines and a JSON text sequence differ.
fn different_query_shapes(types: &[&str]) -> bool {
    let mut shapes = types.iter().filter_map(|text| Media::parse(text)).map(|m| {
        (
            crate::sequence::Framing::of(&m),
            url_form(&m),
            m.kind() == "multipart",
            m.is("application", "linkset"),
        )
    });
    shapes
        .next()
        .is_some_and(|first| shapes.any(|next| next != first))
}

/// The client's late key writer compares these properties on an
/// uncoded string. This affects the recovery warning only. OA31-078
/// decides independently whether the binding needs to make a choice.
fn client_distinguishes_plain_key(types: &[&str]) -> bool {
    let mut writers = types.iter().filter_map(|text| Media::parse(text)).map(|m| {
        (
            m.parameter("charset").is_none_or(|s| s == "utf-8"),
            m.json(),
            m.kind() == "text",
        )
    });
    writers
        .next()
        .is_some_and(|first| writers.any(|next| next != first))
}

/// What a whole-query member whose contentType names no one type needs.
pub(crate) fn query_part_media_required(name: &str) -> (Message, crate::Remedy) {
    (
        message!(
            "The whole-query member {:?} cannot be sent: its contentType is a list or range, so the binding's querystringPartMedia must choose its type (OA32-014, OA31-078).",
            name
        ),
        part_media_remedy(QUERY_PART_MEDIA, name),
    )
}

pub(crate) fn unsupported_query_list(name: &str, string: bool) -> Stop {
    let remedy = crate::Remedy::implementation("whole-query field encoding");
    crate::stop::classified(
        "body-unsendable",
        message!(
            "This client cannot encode the whole-query member {:?} from this list of media types. The types write the same representation, so the binding need not choose one (OA31-078).",
            name
        ),
        string.then_some(RefusalClass::NotSupported),
        if string { remedy } else { remedy.stated() },
    )
}

/// The client reported a missing choice on an elected key. Its writer
/// builds this field after the binding's choices have been checked, without
/// passing the member's choice to the new field.
pub(crate) fn query_key_media_required(name: &str, parts: Option<JsonRef<'_>>) -> Stop {
    let Some(selected) = part_choice(parts, name).and_then(|choice| choice.media()) else {
        let (message, remedy) = query_part_media_required(name);
        return crate::stop::classified(
            "body-unsendable",
            message.fixed(" This client cannot apply that choice when an API key supplies the member of this form."),
            RefusalClass::CannotBeSent,
            remedy,
        );
    };
    // OA31-073 and OA31-074 admit a string as JSON or UTF-8 text. A
    // sequence, a nested form or a modeled linkset has different rules.
    // The writer stopped before checking the actual value against them.
    let admits_string = Media::parse(&selected).is_some_and(|media| {
        !media.defective()
            && !media.sequential()
            && media.kind() != "multipart"
            && !media.is("application", "linkset")
            && matches!(media.row(), media::Row::Text | media::Row::Json)
            && media.parameter("charset").is_none_or(|s| s == "utf-8")
    });
    let remedy = crate::Remedy::implementation("whole-query field encoding");
    crate::stop::classified(
        "body-unsendable",
        message!(
            "This client cannot encode the whole-query member {:?} using the binding's media choice when an API key supplies its value in this form.",
            name
        ),
        admits_string.then_some(RefusalClass::NotSupported),
        if admits_string {
            remedy
        } else {
            remedy.stated()
        },
    )
}

/// How a member's value becomes octets in the media branch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Compact JSON text.
    Json,
    /// A string's text, a number's canonical numeral or a boolean.
    Text,
    /// The octets a canonical Base64 string encodes.
    Octets,
    /// Decided by the value's own JSON type, as the first four rows of OAS's defaults.
    ByValue,
}

/// One media-branch field or part: its media type and its octets.
struct Piece {
    /// The Encoding Object's `contentType` as written, or OAS's default.
    media: String,
    octets: Vec<u8>,
    /// How the value became the octets: `Json`, `Text` or `Octets`.
    kind: Kind,
}
impl Piece {
    /// Whether the media type falls in the content table's last row, whose octets come
    /// from Base64 and whose part carries `filename="blob"`.
    fn binary(&self) -> bool {
        self.kind == Kind::Octets
    }
}

/// One `multipart/form-data` member: its name and what the client frames for it.
pub(crate) struct Field {
    pub name: String,
    pub content: FieldContent,
}
/// What one `multipart/form-data` member gives the client.
pub(crate) enum FieldContent {
    /// A media-branch member's parts in order, each with its media type. `array` when the
    /// member's value is an array whose items are each a part.
    Parts {
        parts: Vec<MediaPart>,
        array: bool,
    },
    /// A style-branch member's exact value, read from compact JSON text, its object members
    /// in order and its numbers canonical. The client serializes it by the member's Encoding
    /// Object, as a query would, into parts that carry no `Content-Type` and no
    /// percent-encoding (OA31-077, OA31-082); the adapter has checked the pairs it emits.
    Styled(Value),
    FramedStyle(Vec<(String, String)>),
}
/// One media-branch part of a `multipart/form-data` member: its media type, what the client
/// writes as its content, and its file name: the one given for it, or `blob` for a binary
/// part without one.
pub(crate) struct MediaPart {
    pub media: Option<String>,
    pub payload: Payload,
    pub filename: Option<Cow<'static, str>>,
}
/// What the client writes as a media-branch part's content.
pub(crate) enum Payload {
    /// These octets, as they are: a binary part's, or any part under a declared
    /// `contentType`.
    Octets(Vec<u8>),
    /// This exact value, for a part under OAS's default media type, which the client
    /// chooses from the declarations or, where none decides, from the value's JSON type:
    /// a text part's text as a JSON string, or a JSON part's compact JSON text. Its content
    /// is that text, and its media type the one the adapter chose ([`client_media`]).
    Value(Value),
}

/// How one member is written.
enum Plan {
    /// A URL form or ordered mixed content inside one named part. The 3.2 client writes it from the logical object.
    NestedForm,
    /// The style branch, under its Encoding Object.
    Styled(Value),
    /// The media branch: the declared `contentType` as written with its kind, or else OAS's
    /// default kind; for an array value, each item's. Without a declared `contentType`, a
    /// `multipart/form-data` part also carries the schema the client reads for it
    /// ([`client_schema`]), by which it chooses the part's media type.
    Media {
        declared: Option<(String, Kind)>,
        kind: Kind,
        client: Option<Value>,
        /// An identity-coded part in the style branch carries only its disposition.
        style_octets: bool,
        /// The client defaults a 3.1 binary string to text. Frame this form in the adapter.
        frame_binary_string: bool,
    },
}

/// The client's request limits, charged as a form body is written: its content octets
/// (`body_bytes`), its fields or parts (`form_parts`) and, in multipart, the names and media
/// types copied for each part (`form_metadata_bytes`). The part limit also bounds headers.
struct Budget<'l> {
    limits: &'l Limits,
    bytes: usize,
    parts: usize,
    metadata: usize,
    /// The limit a charge passed, by its setting and bound, once one has.
    failed: Option<(&'static str, usize)>,
}
impl<'l> Budget<'l> {
    fn new(limits: &'l Limits) -> Self {
        Self {
            limits,
            bytes: 0,
            parts: 0,
            metadata: 0,
            failed: None,
        }
    }
    /// The content octets still available.
    fn remaining(&self) -> usize {
        self.limits.body_bytes.saturating_sub(self.bytes)
    }
    /// Charge `n` to `count` within `bound`, noting `setting` when it passes.
    fn charge(
        count: &mut usize,
        n: usize,
        bound: usize,
        setting: &'static str,
        failed: &mut Option<(&'static str, usize)>,
    ) -> Option<()> {
        match count.checked_add(n).filter(|c| *c <= bound) {
            Some(charged) => {
                *count = charged;
                Some(())
            }
            None => {
                failed.get_or_insert((setting, bound));
                None
            }
        }
    }
    fn bytes(&mut self, n: usize) -> Option<()> {
        let bound = self.limits.body_bytes;
        Self::charge(
            &mut self.bytes,
            n,
            bound,
            "limits.body_bytes",
            &mut self.failed,
        )
    }
    fn part(&mut self) -> Option<()> {
        let bound = self.limits.form_parts;
        Self::charge(
            &mut self.parts,
            1,
            bound,
            "limits.form_parts",
            &mut self.failed,
        )
    }
    fn metadata(&mut self, n: usize) -> Option<()> {
        let bound = self.limits.form_metadata_bytes;
        Self::charge(
            &mut self.metadata,
            n,
            bound,
            "limits.form_metadata_bytes",
            &mut self.failed,
        )
    }
    /// The reason the limit a charge passed gives, once one has.
    fn passed(&self) -> Option<ValueProblem> {
        self.failed.map(|(setting, bound)| past(setting, bound))
    }
    fn problem(&self) -> ValueProblem {
        self.passed().expect("a failed charge names its setting")
    }
}

/// `application/x-www-form-urlencoded` content written as it is charged: each field counts
/// against `form_parts`, and each byte against `body_bytes` before it is appended.
struct Urlencoded<'l> {
    text: String,
    budget: Budget<'l>,
}
impl Urlencoded<'_> {
    /// Begin a field: one more field, after a `&` when it is not the first.
    fn field(&mut self) -> Option<()> {
        self.budget.part()?;
        if !self.text.is_empty() {
            self.raw("&")?;
        }
        Some(())
    }
    /// A delimiter or separator, written as it is.
    fn raw(&mut self, text: &str) -> Option<()> {
        self.budget.bytes(text.len())?;
        self.text.push_str(text);
        Some(())
    }
    fn component(&mut self, octets: &[u8], encoding: UrlEncoding) -> Option<()> {
        encoding
            .write(octets, |chunk| self.raw(chunk).ok_or(()))
            .ok()
    }
}

/// The `application/x-www-form-urlencoded` content of `body`, within the client's request
/// limits, or why it cannot be sent here.
pub(crate) fn urlencoded(
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
) -> Result<String, Unsendable> {
    let mut out = Urlencoded {
        text: String::new(),
        budget: Budget::new(limits),
    };
    for (name, value, plan) in plan(body, form, false)? {
        let name: &str = &name;
        let failed = |out: &Urlencoded<'_>, reason: ValueProblem| {
            Unsendable::member(name, out.budget.passed().unwrap_or(reason))
        };
        match plan {
            Plan::NestedForm => {
                return Err(Unsendable::member(name, ValueProblem::from(NESTED_FORM)));
            }
            Plan::Styled(encoding) => {
                styled_fields(name, value, &encoding, limits, &mut out)
                    .map_err(|why| failed(&out, why))?;
            }
            Plan::Media { declared, kind, .. } => {
                for (item, kind) in items(value, kind) {
                    let piece = piece(
                        item,
                        kind,
                        declared.as_ref(),
                        limits,
                        out.budget.remaining(),
                        true,
                    )
                    .map_err(|reason| Unsendable::member(name, reason))?;
                    check_text(&piece, name, false)?;
                    let written = out.field().and_then(|()| {
                        out.component(name.as_bytes(), UrlEncoding::Form)?;
                        out.raw("=")?;
                        out.component(&piece.octets, UrlEncoding::Form)
                    });
                    if written.is_none() {
                        return Err(failed(&out, form_work_limit(limits)));
                    }
                }
            }
        }
    }
    Ok(out.text)
}

fn deep_object(encoding: &Value) -> bool {
    encoding
        .get("style")
        .is_some_and(|s| s.as_str() == Some("deepObject"))
}

/// Why a style-branch form member's value cannot be sent under `deepObject` in 3.2, whose
/// table admits an object alone, for each item of an array (OA32-019, OA32-031).
fn deep_object_value(encoding: Option<&Value>, value: JsonRef<'_>) -> Option<ValueProblem> {
    if !encoding.is_some_and(deep_object) {
        return None;
    }
    let refused = |v: JsonRef<'_>| !matches!(v.kind(), JsonKind::Object | JsonKind::Null);
    let (lead, kind) = match value.elements() {
        Some(mut items) => ("one of its items is ", items.find(|v| refused(*v))?.kind()),
        None => ("its value is ", Some(value).filter(|v| refused(*v))?.kind()),
    };
    Some(ValueProblem::from(message!(
        "{}{}, and deepObject takes an object (OA32-031)",
        Message::from(lead),
        Message::from(crate::request::kind_name(kind))
    )))
}

/// The first member of a 3.2 whole query's form that [`deep_object_value`] refuses.
pub(crate) fn deep_object_member(
    value: JsonRef<'_>,
    form: Form<'_>,
) -> Option<(String, ValueProblem)> {
    value.members()?.find_map(|member| {
        let name = member.name.as_str()?;
        let why = deep_object_value(form.encoding?.get(&name).as_ref(), member.value)?;
        Some((name.into_owned(), why))
    })
}

/// The `multipart/form-data` fields of `body`, for the client or adapter to frame, within the client's
/// request limits as it charges them ([`Charges`]), or why they cannot be sent here. A
/// member that contributes no part is left out. A boundary attempt selects adapter framing.
pub(crate) fn multipart(
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
) -> Result<(Vec<Field>, Option<usize>), Unsendable> {
    let ascii_default = match body.get("_charset_").and_then(|value| value.as_str()) {
        None => false,
        Some(charset) if charset.eq_ignore_ascii_case("utf-8") => false,
        Some(charset) if charset.eq_ignore_ascii_case("us-ascii") => true,
        Some(_) => {
            return Err(Unsendable::member("_charset_", DEFAULT_CHARSET)
                .classified(crate::RefusalClass::CannotBeSent));
        }
    };
    let mut budget = Budget::new(limits);
    let mut charges = Charges::default();
    let mut fields = Vec::new();
    let plans = plan(body, form, true)?;
    let adapter_framed = form.adapter_framed
        || (form.binary_format_default
            && plans.iter().any(|(_, _, plan)| {
                matches!(
                    plan,
                    Plan::Media {
                        frame_binary_string: true,
                        ..
                    }
                )
            }));
    for (name, value, plan) in plans {
        let name: &str = &name;
        let failed = |budget: &Budget<'_>, charges: &Charges, reason: ValueProblem| {
            Unsendable::member(
                name,
                budget
                    .passed()
                    .or_else(|| charges.exceeded(limits))
                    .unwrap_or(reason),
            )
        };
        // The client resolves the Encoding headers once for this field.
        let (headers, resolved) = encoding_headers(form.encoding, name).ok_or_else(|| {
            Unsendable::member(name, "its Encoding Object's headers is not an object")
                .classified(crate::RefusalClass::Unusable)
        })?;
        let (declared, kind, client, style_octets) = match plan {
            Plan::Media {
                declared,
                kind,
                client,
                style_octets,
                ..
            } => (declared, kind, client, style_octets),
            Plan::NestedForm => {
                return Err(Unsendable::member(name, ValueProblem::from(NESTED_FORM)));
            }
            Plan::Styled(encoding) => {
                let styled = styled_parts(
                    name,
                    value,
                    &encoding,
                    &mut budget,
                    &mut charges,
                    ascii_default,
                    adapter_framed,
                )
                .map_err(|why| Unsendable::member(name, why))?;
                if let Some(content) = styled {
                    // The field and its one plan, which reads the headers once.
                    charges.plan = charges.plan.saturating_add(2).saturating_add(headers);
                    charges.resolutions = charges.resolutions.saturating_add(resolved);
                    charges
                        .field(name, limits)
                        .ok_or_else(|| failed(&budget, &charges, form_work_limit(limits)))?;
                    fields.push(Field {
                        name: name.to_owned(),
                        content,
                    });
                }
                continue;
            }
        };
        if !part_name(name) {
            return Err(Unsendable::member(name, part_name_problem(name)));
        }
        let mut parts = Vec::new();
        let mut names = part_names(form.file_names, name, value);
        for (item, kind) in items(value, kind) {
            let piece = piece(
                item,
                kind,
                declared.as_ref(),
                limits,
                budget.remaining(),
                false,
            )
            .map_err(|reason| Unsendable::member(name, reason))?;
            check_text(&piece, name, ascii_default)?;
            if !piece.binary() && !client_part_charset(&piece.media) {
                return Err(Unsendable::member(
                    name,
                    "its media type names a charset other than UTF-8, which the client does not write",
                ).classified(crate::RefusalClass::NotSupported));
            }
            let media = (!style_octets).then_some(piece.media.as_str());
            let media_len = media.map_or(0, str::len);
            let binary = !style_octets
                && declared
                    .as_ref()
                    .map_or(piece.binary(), |(_, kind)| *kind == Kind::Octets);
            let filename = match names.next().flatten() {
                Some(given) => Some(Cow::Owned(given.to_owned())),
                None => binary.then_some(Cow::Borrowed(BLOB)),
            };
            let named = filename.as_deref().map_or(0, str::len);
            let charged = budget
                .part()
                // `Content-Disposition` and `Content-Type`.
                .and_then(|()| {
                    budget.bytes(
                        PART_FRAMING
                            .saturating_add(name.len())
                            .saturating_add(if filename.is_some() {
                                FILENAME_FRAMING.saturating_add(named)
                            } else {
                                0
                            })
                            .saturating_add(if style_octets {
                                0
                            } else {
                                CONTENT_TYPE_FRAMING
                            })
                            .saturating_add(media_len)
                            .saturating_add(piece.octets.len()),
                    )
                })
                .and_then(|()| {
                    budget.metadata(name.len().saturating_add(named).saturating_add(media_len))
                })
                .and_then(|()| charges.part(named.saturating_add(media_len), limits));
            if charged.is_none() {
                return Err(failed(&budget, &charges, form_work_limit(limits)));
            }
            // Its headers' and content's writes: the disposition and its closing quote,
            // the name, the file name and what stands around it in three, the `Content-Type`
            // line in two, the blank line, and the content.
            charges.written(
                4usize
                    .saturating_add(units(name.len()))
                    .saturating_add(if filename.is_some() { 2 } else { 0 })
                    .saturating_add(units(named))
                    .saturating_add(units(media_len))
                    .saturating_add(units(piece.octets.len())),
            );
            if let Some(media) = media {
                charges.collide(media.as_bytes(), limits.boundary_attempts);
            }
            if let Some(filename) = &filename {
                charges.collide(filename.as_bytes(), limits.boundary_attempts);
            }
            charges.collide(&piece.octets, limits.boundary_attempts);
            let taken = |cause: &dynamic_openapi_client::Diagnostic| {
                let problem = if cause.code() == dynamic_openapi_client::diagnostics::Code::Limit {
                    ValueProblem::json_limit(cause, limits)
                } else {
                    ValueProblem::from("its JSON representation cannot be read")
                };
                Unsendable::member(name, problem)
            };
            let payload = match (adapter_framed || declared.is_some(), piece.kind) {
                (true, _) | (false, Kind::Octets) => Payload::Octets(piece.octets),
                (false, Kind::Json) => Payload::Value(
                    Value::parse(&piece.octets, limits.clone()).map_err(|cause| taken(&cause))?,
                ),
                (false, _) => {
                    let json = std::str::from_utf8(&piece.octets)
                        .ok()
                        .and_then(|text| serde_json_compat::to_string(text).ok())
                        .ok_or_else(|| Unsendable::member(name, "its text is not UTF-8"))?;
                    Payload::Value(
                        Value::parse(json.as_bytes(), limits.clone())
                            .map_err(|cause| taken(&cause))?,
                    )
                }
            };
            // Under OAS's default, the client chooses the part's media type itself; where
            // its choice is not the one the kinds make, the part cannot be sent here.
            if declared.is_none() && !adapter_framed {
                let given = match &payload {
                    Payload::Octets(_) => None,
                    Payload::Value(value) => Some(value.kind()),
                };
                if client_media(client.as_ref(), given, form.openapi30)
                    != Some(piece.media.as_str())
                {
                    return Err(Unsendable::member(
                        name,
                        "the client would give its part another default media type than the kind does",
                    ).classified(crate::RefusalClass::NotSupported));
                }
            }
            parts.push(MediaPart {
                media: (!style_octets).then_some(piece.media),
                payload,
                filename,
            });
        }
        if parts.is_empty() {
            continue;
        }
        // The client reads a declared `contentType` as written, its spaces and tabs around it
        // included, within `form_metadata_bytes` before it trims it.
        let written = form
            .encoding
            .and_then(|e| e.get(name))
            .and_then(|e| e.get("contentType"))
            .and_then(|t| t.as_str().map(str::len));
        if declared.is_some() && written.is_some_and(|n| n > limits.form_metadata_bytes) {
            return Err(Unsendable::member(
                name,
                past("limits.form_metadata_bytes", limits.form_metadata_bytes),
            ));
        }
        // Every part's header holds the name.
        charges.collide(name.as_bytes(), limits.boundary_attempts);
        let array = value.kind() == JsonKind::Array;
        // The field, then [`client_fields`]' choice: a member that is not an array and makes
        // one part is planned twice, the part as the field's value and again as itself;
        // otherwise each part once. The field's header declarations are read once.
        let units = if !array && parts.len() == 1 {
            4
        } else {
            parts.len().saturating_mul(3)
        };
        charges.plan = charges
            .plan
            .saturating_add(1)
            .saturating_add(units)
            .saturating_add(headers);
        charges.resolutions = charges.resolutions.saturating_add(resolved);
        charges
            .field(name, limits)
            .ok_or_else(|| failed(&budget, &charges, form_work_limit(limits)))?;
        fields.push(Field {
            name: name.to_owned(),
            content: FieldContent::Parts { parts, array },
        });
    }
    if fields.is_empty() {
        return Err(Unsendable::empty_multipart());
    }
    let boundary = budget
        .bytes(CLOSE_FRAMING)
        .and_then(|()| charges.finish(limits))
        .ok_or_else(|| {
            Unsendable::body(
                budget
                    .passed()
                    .or_else(|| charges.exceeded(limits))
                    .unwrap_or_else(|| form_work_limit(limits)),
            )
        })?;
    Ok((fields, adapter_framed.then_some(boundary)))
}

/// Frame checked multipart fields when the adapter must supply the headers and octets.
pub(crate) fn frame_parts(fields: Vec<Field>, attempt: usize) -> (Vec<u8>, String) {
    let boundary = format!("openapi-boundary-{attempt:016x}");
    let mut bytes = Vec::new();
    for field in fields {
        let parts = match field.content {
            FieldContent::Parts { parts, .. } => parts,
            FieldContent::FramedStyle(pairs) => {
                for (name, text) in pairs {
                    bytes.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{text}\r\n").as_bytes());
                }
                continue;
            }
            FieldContent::Styled(_) => unreachable!("composed bodies have preframed style parts"),
        };
        for part in parts {
            let Payload::Octets(octets) = part.payload else {
                unreachable!("the composed form planner serializes each part")
            };
            bytes.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"",
                    field.name,
                )
                .as_bytes(),
            );
            if let Some(filename) = part.filename {
                bytes.extend_from_slice(format!("; filename=\"{filename}\"").as_bytes());
            }
            if let Some(media) = part.media {
                bytes.extend_from_slice(b"\r\nContent-Type: ");
                bytes.extend_from_slice(media.as_bytes());
            }
            bytes.extend_from_slice(b"\r\n\r\n");
            bytes.extend(octets);
            bytes.extend_from_slice(b"\r\n");
        }
    }
    bytes.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (bytes, boundary)
}

/// A form writer whose work count overflows still refuses under the work bound.
fn form_work_limit(limits: &Limits) -> ValueProblem {
    past("limits.form_work", limits.form_work)
}
/// The octets the client frames a multipart part with beside its name, media type,
/// filename and content: the delimiter line, `--`, the boundary and CR LF;
/// `Content-Disposition: form-data; name="` and the closing `"`; the blank line's CR LF CR
/// LF; and the CR LF ending the part.
const PART_FRAMING: usize = 2 + BOUNDARY + 2 + 38 + 1 + 4 + 2;
/// The boundary's octets, whichever attempt the client chooses: `openapi-boundary-` and the
/// attempt's 16 lowercase hexadecimal digits.
const BOUNDARY: usize = 33;
/// The filename of a binary part whose file has no given name.
const BLOB: &str = "blob";
/// `; filename="` and its closing `"`.
const FILENAME_FRAMING: usize = 12 + 1;
/// CR LF and `Content-Type: ` before a media-branch part's media type.
const CONTENT_TYPE_FRAMING: usize = 16;
/// The close delimiter: `--`, the boundary, `--` and CR LF.
const CLOSE_FRAMING: usize = 2 + BOUNDARY + 4;

/// The units of form work one `put` of `octets` octets costs the client: one for each 4,096
/// octets, none for none.
fn units(octets: usize) -> usize {
    octets.div_ceil(4096)
}

/// The member's Encoding `headers`, read once for the logical field: how many there are,
/// and how many name `Content-Transfer-Encoding`, which the client
/// resolves. `None` when `headers` is not an object.
fn encoding_headers(encoding: Option<&Value>, name: &str) -> Option<(usize, usize)> {
    let Some(headers) = encoding
        .and_then(|e| e.get(name))
        .and_then(|e| e.get("headers"))
    else {
        return Some((0, 0));
    };
    let (mut all, mut resolved) = (0usize, 0usize);
    for (header, _) in headers.members()? {
        all += 1;
        if header.eq_ignore_ascii_case("content-transfer-encoding") {
            resolved += 1;
        }
    }
    Some((all, resolved))
}

/// What the client charges as it takes, plans and writes a multipart body, beside the
/// content octets, parts, header lines and copied names [`Budget`] holds.
///
/// Its form writer counts units of `form_work`: one for each field; for each plan of a part,
/// one and one for each Encoding header it reads, and for a media-branch part one more and
/// two choosing its media type; for a style-branch member one for each event of its walk and
/// one for each piece it stores. Then for each boundary it tries, one and a scan of every
/// part, and a count and an output pass of the whole body, each `put` of each piece costing
/// one unit for each 4,096 octets ([`units`]). It resolves each Encoding header but
/// `Content-Type` for each plan within `descriptor_work` and `nodes`, and tries the boundaries
/// `openapi-boundary-` and 16 hexadecimal digits in turn, within `boundary_attempts`, taking
/// the first the parts do not hold. On taking the fields it charges, in a budget of its own,
/// one unit for each field, each explicit part and each earlier field it compares a name
/// with, and the field names, filenames and media types within `form_metadata_bytes`.
#[derive(Default)]
struct Charges {
    /// Units planning the fields.
    plan: usize,
    /// Units of one scan of every part for a boundary, beside its own unit.
    scan: usize,
    /// Units of one count or output pass of every part, beside the close delimiter's.
    pass: usize,
    /// Encoding headers resolved.
    resolutions: usize,
    /// Fields and explicit parts taken, and the names, filenames and media types taken.
    fields: usize,
    parts: usize,
    taken: usize,
    /// The boundary attempts whose boundary the parts hold.
    collisions: BTreeSet<u64>,
}
impl Charges {
    /// The units of form work in all, with `failed` boundaries tried before the one chosen.
    fn total(&self, failed: usize) -> Option<usize> {
        let scans = failed
            .checked_add(1)?
            .checked_mul(self.scan.checked_add(1)?)?;
        let passes = self.pass.checked_add(3)?.checked_mul(2)?;
        self.plan.checked_add(scans)?.checked_add(passes)
    }
    /// Whether the work so far, with the first boundary chosen, which no later one makes
    /// cheaper, is within `form_work`, so that nothing is built past it.
    fn within(&self, limits: &Limits) -> Option<()> {
        (self.total(0)? <= limits.form_work && self.taken <= limits.form_metadata_bytes)
            .then_some(())
    }
    /// One field taken, under `name`.
    fn field(&mut self, name: &str, limits: &Limits) -> Option<()> {
        self.fields += 1;
        self.taken = self.taken.saturating_add(name.len());
        self.within(limits)
    }
    /// One explicit part taken, with its filename and media type.
    fn part(&mut self, metadata: usize, limits: &Limits) -> Option<()> {
        self.parts += 1;
        self.taken = self.taken.saturating_add(metadata);
        self.within(limits)
    }
    /// One part written in `units` units: once in each scan, with the CR LF after it, and
    /// once in each pass, with its delimiter line and the CR LF ending it.
    fn written(&mut self, units: usize) {
        self.scan = self.scan.saturating_add(units).saturating_add(1);
        self.pass = self.pass.saturating_add(units).saturating_add(4);
    }
    /// Note each boundary of an attempt below `attempts` that `octets` hold. Two never
    /// overlap, since a boundary's only `o` are its 1st and 10th characters and its digits
    /// hold none, so each found is passed over whole, and the work is linear.
    fn collide(&mut self, octets: &[u8], attempts: usize) {
        const PREFIX: &[u8] = b"openapi-boundary-";
        let mut at = 0;
        while let Some(found) = octets[at..].iter().position(|&b| b == b'o') {
            let start = at + found;
            let candidate = &octets[start..];
            if candidate.len() >= BOUNDARY && candidate.starts_with(PREFIX) {
                let digits = &candidate[PREFIX.len()..BOUNDARY];
                if digits
                    .iter()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    let attempt = digits.iter().fold(0u64, |n, &d| {
                        let digit = if d.is_ascii_digit() {
                            d - b'0'
                        } else {
                            d - b'a' + 10
                        };
                        (n << 4) | u64::from(digit)
                    });
                    if usize::try_from(attempt).is_ok_and(|a| a < attempts) {
                        self.collisions.insert(attempt);
                    }
                    at = start + BOUNDARY;
                    continue;
                }
            }
            at = start + 1;
        }
    }
    /// The reason the first of the client's limits the charges so far pass gives, if one
    /// is passed: the names, filenames and media types taken, the form work, the Encoding
    /// headers resolved, and the boundaries tried.
    fn exceeded(&self, limits: &Limits) -> Option<ValueProblem> {
        let compared = self.fields.saturating_mul(self.fields.saturating_sub(1)) / 2;
        let taken = self
            .fields
            .saturating_add(compared)
            .saturating_add(self.parts);
        let mut failed = 0usize;
        while self.collisions.contains(&(failed as u64)) {
            failed += 1;
        }
        if self.taken > limits.form_metadata_bytes {
            Some(past(
                "limits.form_metadata_bytes",
                limits.form_metadata_bytes,
            ))
        } else if self.resolutions > limits.nodes && limits.nodes < limits.descriptor_work {
            Some(past("limits.nodes", limits.nodes))
        } else if self.resolutions > limits.descriptor_work {
            Some(past("limits.descriptor_work", limits.descriptor_work))
        } else if failed >= limits.boundary_attempts {
            Some(past("limits.boundary_attempts", limits.boundary_attempts))
        } else if taken > limits.form_work
            || self.total(failed).is_none_or(|t| t > limits.form_work)
        {
            Some(past("limits.form_work", limits.form_work))
        } else {
            None
        }
    }
    /// Whether the client takes and writes the body within its limits: taking the fields,
    /// resolving the headers, choosing a boundary and the form work in all.
    fn finish(&self, limits: &Limits) -> Option<usize> {
        let compared = self.fields.checked_mul(self.fields.saturating_sub(1))? / 2;
        let taken = self.fields.checked_add(compared)?.checked_add(self.parts)?;
        if taken > limits.form_work
            || self.taken > limits.form_metadata_bytes
            || self.resolutions > limits.descriptor_work.min(limits.nodes)
        {
            return None;
        }
        let mut failed = 0u64;
        while self.collisions.contains(&failed) {
            failed += 1;
        }
        let failed = usize::try_from(failed)
            .ok()
            .filter(|failed| *failed < limits.boundary_attempts)?;
        (self.total(failed)? <= limits.form_work).then_some(failed)
    }
}

/// Each media-branch field's parts as the client takes them, none for a style-branch field:
/// a part carries its media type and its file name; its content is octets, or under OAS's default a value whose media type the client chooses as the
/// adapter did.
pub(crate) fn client_parts(fields: &[Field]) -> Vec<Vec<Part<'_>>> {
    fields
        .iter()
        .map(|field| match &field.content {
            FieldContent::Parts { parts, .. } => parts
                .iter()
                .map(|piece| {
                    let part = match &piece.payload {
                        Payload::Octets(octets) => Part::bytes(octets.as_slice()),
                        Payload::Value(value) => Part::value(value.clone()),
                    }
                    .media_type(
                        piece
                            .media
                            .as_deref()
                            .expect("client media parts carry Content-Type"),
                    );
                    match piece.filename.as_deref() {
                        Some(filename) => part.filename(filename),
                        None => part,
                    }
                })
                .collect(),
            FieldContent::Styled(_) | FieldContent::FramedStyle(_) => Vec::new(),
        })
        .collect()
}

/// The fields the client takes, with each media-branch field's parts ([`client_parts`]): a
/// style-branch field is its exact value, which the client serializes into parts without
/// `Content-Type`; a member that is not an array and makes one part is that part; and any
/// other is its parts.
pub(crate) fn client_fields<'a>(
    fields: &'a [Field],
    parts: &'a [Vec<Part<'a>>],
) -> impl Iterator<Item = FormField<'a>> + 'a {
    fields
        .iter()
        .zip(parts)
        .map(|(field, parts)| match &field.content {
            FieldContent::FramedStyle(_) => unreachable!("composed bodies are already framed"),
            FieldContent::Styled(value) => FormField::exact(field.name.as_str(), value.clone()),
            FieldContent::Parts { array: false, .. } if parts.len() == 1 => {
                FormField::part(field.name.as_str(), parts[0].clone())
            }
            FieldContent::Parts { .. } => FormField::parts(field.name.as_str(), parts.as_slice()),
        })
}

/// Whether the client takes a part, or a `multipart/form-data` body, under this media type:
/// one that names no `charset`, or `charset=utf-8`. Another waits on the client and is refused
/// here, before any challenge. [`client_part_charset`] adds text parts in US-ASCII.
pub(crate) fn client_charset(media: &str) -> bool {
    Media::parse(media).is_some_and(|m| m.parameter("charset").is_none_or(|c| c == "utf-8"))
}

/// Whether the client writes a part under this media type: [`client_charset`], or `text/*` in
/// US-ASCII, whose text [`crate::content::charset`] has checked (OA31-074).
fn client_part_charset(media: &str) -> bool {
    client_charset(media) || Media::parse(media).is_some_and(|m| ascii_text(&m))
}
fn ascii_text(media: &Media) -> bool {
    media.row() == media::Row::Text
        && media.kind() == "text"
        && media.parameter("charset") == Some("us-ascii")
}

/// Whether a part name can be sent: ASCII, with no `"`, `\` or control character (OA31-082).
fn part_name(name: &str) -> bool {
    name.bytes()
        .all(|b| (0x20..0x7F).contains(&b) && !matches!(b, b'"' | b'\\'))
}

fn part_name_problem(name: &str) -> ValueProblem {
    if name.bytes().any(|b| !(0x20..0x7f).contains(&b)) {
        ValueProblem::excluded(
            "its part name contains a character outside printable ASCII (OA31-082)",
        )
    } else {
        "its part name holds a quote or backslash (OA31-082)".into()
    }
}

const DEFAULT_CHARSET: &str =
    "the default charset of a multipart form must be UTF-8 or US-ASCII (OA31-074)";
const MULTIPART_ASCII: &str =
    "it holds non-ASCII text without a charset, and the form's _charset_ is US-ASCII (OA31-074)";

/// A style-branch `multipart/form-data` member's exact value for the client to serialize,
/// after checking and charging each part its pairs make: its name, `name[key]` for a
/// `deepObject` member, can be sent; each part counts against `form_parts`, its one header
/// line against `headers`, its framing and content against `body_bytes` and its name
/// against `form_metadata_bytes`; and the client's work walking the value and writing each
/// part, and the boundaries the part holds, are charged ([`Charges`]). Each piece of a
/// pair's value is charged as it is produced, so nothing past a limit is built. Its content
/// is the value's UTF-8 octets, which a part without `Content-Type` carries in the form's
/// charset (OA31-077, RFC 7578 sections 4.4 and 5.1.2). `Ok(None)` when the member emits
/// no pair. The error identifies a refused part name, charset or client limit when known.
fn styled_parts(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    budget: &mut Budget<'_>,
    charges: &mut Charges,
    ascii_default: bool,
    framed: bool,
) -> Result<Option<FieldContent>, ValueProblem> {
    let limits = budget.limits;
    let attempts = limits.boundary_attempts;
    let deep = encoding
        .get("style")
        .is_some_and(|style| style.as_str() == Some("deepObject"));
    // The walk's events not yet charged: its first, and under `deepObject` one for each
    // 4,096 octets of the name it checks for brackets, charged with the first pair.
    let mut walk = 1usize.saturating_add(if deep { units(name.len()) } else { 0 });
    let mut emitted = false;
    // The part being charged: its emitted name's octets, its pieces so far, the units of its
    // content's writes, and whether the delimiter is checked in each piece.
    let joined = matches!(value.kind(), JsonKind::Array | JsonKind::Object)
        && encoding.get("explode").and_then(|flag| flag.as_bool()) == Some(false);
    let scan_delimiter = joined
        || encoding
            .get("style")
            .is_some_and(|s| matches!(s.as_str(), Some("spaceDelimited" | "pipeDelimited")));
    let (mut emitted_name, mut written) = (0usize, 0usize);
    let mut pairs = Vec::<(String, String)>::new();
    let mut separator = None;
    let exact = canonical_field(value, limits)?;
    styled_pairs(name, &exact, encoding, limits, true, |event| {
        match event {
            PairEvent::Start(name, key) => {
                let key_text = key.unwrap_or_default();
                if let Some(invalid) = [name, key_text].into_iter().find(|part| !part_name(part)) {
                    return Err(part_name_problem(invalid));
                }
                let brackets = if key.is_some() { 2 } else { 0 };
                emitted_name = name
                    .len()
                    .saturating_add(key_text.len())
                    .saturating_add(brackets);
                written = 0;
                separator = None;
                // `Content-Disposition` alone.
                budget
                    .part()
                    .and_then(|()| budget.bytes(PART_FRAMING.saturating_add(emitted_name)))
                    .and_then(|()| budget.metadata(emitted_name))
                    .ok_or_else(|| budget.problem())?;
                // Under `deepObject` the walk checks the key for brackets, one event for
                // each 4,096 octets.
                if key.is_some() {
                    walk = walk.saturating_add(units(key_text.len()));
                }
                charges.collide(name.as_bytes(), attempts);
                charges.collide(key_text.as_bytes(), attempts);
                if framed {
                    let name = key.map_or_else(|| name.to_owned(), |k| format!("{name}[{k}]"));
                    pairs.push((name, String::new()));
                }
            }
            PairEvent::Text(piece, _) => {
                if ascii_default && !piece.is_ascii() {
                    return Err(MULTIPART_ASCII.into());
                }
                // Each piece after the first follows a delimiter, one octet written alone.
                let delimiter = usize::from(separator.is_some());
                budget
                    .bytes(delimiter.saturating_add(piece.len()))
                    .ok_or_else(|| budget.problem())?;
                written = written
                    .saturating_add(delimiter)
                    .saturating_add(units(piece.len()));
                // The walk's events for the piece, which is stored too, and one for each
                // 4,096 octets examined for its delimiter.
                let looked = if scan_delimiter {
                    units(piece.len())
                } else {
                    0
                };
                walk = walk.saturating_add(4).saturating_add(looked);
                if let Some((_, text)) = pairs.last_mut() {
                    if let Some(ch) = separator {
                        text.push(ch);
                    }
                    text.push_str(piece);
                }
                separator = None;
                charges.collide(piece.as_bytes(), attempts);
                charges.plan = charges.plan.saturating_add(walk);
                walk = 0;
                charges.within(limits).ok_or_else(|| {
                    charges
                        .exceeded(limits)
                        .unwrap_or_else(|| form_work_limit(limits))
                })?;
            }
            PairEvent::Delimiter(text) => separator = text.chars().next(),
            PairEvent::End => {
                // Its writes: the disposition and its closing quote, the name, the blank
                // line and the content.
                charges.written(
                    3usize
                        .saturating_add(units(emitted_name))
                        .saturating_add(written),
                );
                charges.plan = charges.plan.saturating_add(walk);
                walk = 0;
                emitted = true;
                charges.within(limits).ok_or_else(|| {
                    charges
                        .exceeded(limits)
                        .unwrap_or_else(|| form_work_limit(limits))
                })?;
            }
        }
        Ok(())
    })?;
    if !emitted {
        return Ok(None);
    }
    // The JSON text the client reads is no content itself: the client holds it, as every
    // value it takes, to `document_bytes` and to the call's totals, which the caller sums,
    // not to `body_bytes`, which the content charged above is held to.
    Ok(Some(if framed {
        FieldContent::FramedStyle(pairs)
    } else {
        FieldContent::Styled(exact)
    }))
}

pub(crate) fn canonical_field(value: JsonRef<'_>, limits: &Limits) -> Result<Value, ValueProblem> {
    let text = compact(
        value,
        limits.number_conversion_chars,
        limits.depth,
        limits.document_bytes,
    )
    .map_err(|why| match why {
        Unwritten::Depth => past("limits.depth", limits.depth),
        Unwritten::Length => past("limits.document_bytes", limits.document_bytes),
        Unwritten::Numeral => past(
            "limits.number_conversion_chars",
            limits.number_conversion_chars,
        ),
        Unwritten::Undecoded => crate::request::SURROGATE.into(),
    })?;
    crate::request::client_value(&text, limits)
}

/// What a media-branch member contributes in order: an array's items, each with the kind
/// its member gives items, or the value itself. A null member or item contributes nothing.
fn items(value: JsonRef<'_>, kind: Kind) -> impl Iterator<Item = (JsonRef<'_>, Kind)> {
    let array = value.kind() == JsonKind::Array;
    let elements = array
        .then(|| value.elements())
        .flatten()
        .into_iter()
        .flatten();
    let single = (!array).then_some(value).into_iter();
    elements
        .chain(single)
        .filter(|v| v.kind() != JsonKind::Null)
        .map(move |v| (v, kind))
}

/// Whether a member that is not null sends a field or part, or must be planned to be
/// refused: in the style branch (`styled`) every value but `[]` and `{}`, which are undefined
/// and emit no pair ([`styled_pairs`]); in the media branch every value but an array with no
/// item that is not null, since a null item contributes nothing ([`items`]).
fn sends(value: JsonRef<'_>, styled: bool) -> bool {
    match value.kind() {
        JsonKind::Array if styled => value.elements().is_none_or(|mut e| e.next().is_some()),
        JsonKind::Object if styled => value.members().is_none_or(|mut m| m.next().is_some()),
        JsonKind::Array => value
            .elements()
            .is_none_or(|mut e| e.any(|item| item.kind() != JsonKind::Null)),
        _ => true,
    }
}

/// Why a media-branch field or part cannot be sent under its media type when that type
/// falls in the content table's text row: a declared `charset` other than UTF-8 or US-ASCII
/// cannot be, and US-ASCII text holds only ASCII (OA31-074). Without a `charset`, a form
/// member's text is sent as UTF-8 (ruling R3-7): the URL Standard's serializer encodes UTF-8,
/// and RFC 7578 gives a part the form's charset, UTF-8 when nothing names one, in place of
/// RFC 2046's US-ASCII. A media type in another row can be sent; one that does not parse
/// cannot.
fn check_text(piece: &Piece, name: &str, ascii_default: bool) -> Result<(), Unsendable> {
    if piece.binary() {
        return Ok(());
    }
    let media = Media::parse(&piece.media).ok_or_else(|| {
        Unsendable::member(name, "its media type does not parse")
            .classified(crate::RefusalClass::Unusable)
    })?;
    if media.row() != crate::media::Row::Text {
        return Ok(());
    }
    let charset = media.parameter("charset");
    let ascii = piece.octets.is_ascii();
    if ascii_default && charset.is_none() && !ascii {
        return Err(
            Unsendable::member(name, MULTIPART_ASCII).classified(crate::RefusalClass::CannotBeSent)
        );
    }
    crate::content::charset(charset, ascii, true)
        .map_or(Ok(()), |reason| Err(Unsendable::member(name, reason)))
}

/// The members of a form body that send a field or part ([`sends`]), in ascending order of
/// their names' UTF-16 code units, each with how it is written, or why the body cannot be
/// sent here: a body that is not an object, an unreadable Media Type schema, including an
/// unresolved reference, an Encoding Object that makes the body unusable, or a member
/// [`member`] cannot plan. A member that sends nothing is omitted.
fn plan<'a>(
    body: JsonRef<'a>,
    form: Form<'_>,
    multipart: bool,
) -> Result<Vec<(Cow<'a, str>, JsonRef<'a>, Plan)>, Unsendable> {
    let members = body
        .members()
        .ok_or_else(|| Unsendable::body("a form body must be an object (OA31-073)"))?;
    let (rules, schema, properties) = readable(form, multipart).map_err(Unsendable::body)?;
    let mut sending = Vec::new();
    for member in members {
        if member.value.kind() == JsonKind::Null {
            continue;
        }
        let Some(name) = member.name.as_str() else {
            continue;
        };
        let encoding = form.encoding.and_then(|e| e.get(&name));
        let property = properties.as_ref().and_then(|p| p.get(&name));
        let styled = rules.styled(encoding.as_ref());
        let array = member.value.kind() == JsonKind::Array;
        let items = property
            .as_ref()
            .filter(|_| array)
            .and_then(|p| p.get("items"));
        let part_schema = if array {
            items.as_ref()
        } else {
            property.as_ref()
        };
        let identity = multipart && !form.openapi30 && styled && identity_part(part_schema);
        if !sends(member.value, styled && !identity) {
            continue;
        }
        if form.openapi32
            && styled
            && let Some(why) = deep_object_value(encoding.as_ref(), member.value)
        {
            return Err(Unsendable::member(&name, why));
        }
        sending.push((name, member.value, encoding, property));
    }
    sending.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut out = Vec::with_capacity(sending.len());
    for (name, value, encoding, property) in sending {
        let conflict = form.conflicts.and_then(|conflicts| conflicts.get(&*name));
        if let Some(issue) = conflict.and_then(|facts| facts.identity_issue.as_ref()) {
            return Err(Unsendable::member(
                &name,
                ValueProblem {
                    message: issue.message.clone(),
                    class: issue.class,
                    limit: None,
                    remedy: Some(Box::new(issue.remedy.clone())),
                },
            ));
        }
        let choice = part_choice(form.part_media, &name);
        let plan = member(
            property.as_ref(),
            encoding,
            value.kind() == JsonKind::Array,
            rules,
            conflict,
            choice
                .and_then(|choice| choice.media())
                .filter(|_| form.takes_choice(&name, multipart))
                .as_deref(),
            || selected(schema, property.as_ref(), rules),
        )
        .map_err(|why| {
            let problem = if why.message == PART_MEDIA_REQUIRED.message {
                ValueProblem::from(why).with_remedy(part_media_remedy(PART_MEDIA, &name))
            } else {
                part_schema_problem(
                    why,
                    schema,
                    property.as_ref(),
                    value.kind() == JsonKind::Array,
                    rules,
                )
            };
            Unsendable::member(&name, problem)
        })?;
        out.push((name, value, plan));
    }
    Ok(out)
}

/// The rules a form body is written under, its schema and the schema's `properties`, or
/// `None` when no body can be sent under it: a Media Type schema this implementation does
/// not read, including an unresolved reference ([`referenced`]), or an Encoding Object that
/// makes the body unusable.
fn readable(
    form: Form<'_>,
    multipart: bool,
) -> Result<(Rules, Option<&Value>, Option<Value>), ValueProblem> {
    let rules = form.rules(multipart);
    if let Some(issue) = form.schema_issue {
        return Err(ValueProblem {
            message: issue.message.clone(),
            class: issue.class,
            limit: None,
            remedy: Some(Box::new(issue.remedy.clone())),
        });
    }
    if let Some(problem) = form.unreadable {
        return Err(problem.into());
    }
    if form.schema.is_some_and(|s| referenced(s, form.openapi30)) {
        return Err(UNRESOLVED.into());
    }
    check_encodings(form.encoding, rules)?;
    Ok((
        rules,
        form.schema,
        form.schema.and_then(|s| s.get("properties")),
    ))
}
/// Why a form body or member cannot be sent here, as a refusal and a pull's report say it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FormProblem {
    message: &'static str,
    class: Option<RefusalClass>,
    /// Why changing a supplied value cannot make this encoding available.
    limit: Option<FormLimit>,
}
#[derive(Clone, Copy, Debug)]
enum FormLimit {
    Writer(&'static str),
    Rule(&'static str),
}
impl FormProblem {
    const fn new(class: RefusalClass, message: &'static str) -> Self {
        Self {
            message,
            class: Some(class),
            limit: None,
        }
    }
    pub(crate) fn unresolved(class: Option<RefusalClass>) -> Self {
        Self {
            class,
            ..UNRESOLVED
        }
    }

    pub(crate) fn unread_schema(class: Option<RefusalClass>) -> Self {
        Self {
            class,
            // This reader rejects the entire form before inspecting its members.
            // Attribute a known support gap without guessing an unknown cause.
            limit: (class == Some(RefusalClass::NotSupported))
                .then_some(FormLimit::Writer("the declared form schema")),
            message: "its Media Type schema is one this implementation does not read",
        }
    }
}
impl From<FormProblem> for ValueProblem {
    fn from(why: FormProblem) -> Self {
        Self {
            message: why.message.into(),
            class: why.class,
            limit: None,
            remedy: why.limit.map(|limit| {
                Box::new(match limit {
                    FormLimit::Writer(feature) => crate::Remedy::implementation(feature),
                    FormLimit::Rule(rule) => crate::Remedy::ruled_limit(rule),
                })
            }),
        }
    }
}
fn part_schema_problem(
    problem: FormProblem,
    schema: Option<&Value>,
    property: Option<&Value>,
    array: bool,
    rules: Rules,
) -> ValueProblem {
    if let Some(declaration) = misplaced_part_dialect(problem, schema, property, array, rules) {
        return ValueProblem {
            message: crate::form_schema::dialect_message(&declaration.location().pointer),
            class: Some(RefusalClass::Unusable),
            limit: None,
            remedy: Some(Box::new(crate::Remedy::description(
                declaration.location().pointer,
            ))),
        };
    }
    problem.into()
}

fn misplaced_part_dialect(
    problem: FormProblem,
    schema: Option<&Value>,
    property: Option<&Value>,
    array: bool,
    rules: Rules,
) -> Option<Value> {
    if !rules.openapi30
        && (problem.message == UNINDEXED.message || problem.message == PART_SCHEMA.message)
    {
        let selected = property
            .cloned()
            .or_else(|| schema?.get("additionalProperties"));
        let items = selected
            .as_ref()
            .filter(|_| array)
            .and_then(|property| property.get("items"));
        return selected.iter().chain(items.iter()).find_map(|schema| {
            schema
                .get("$schema")
                .filter(|_| schema.get("$id").is_none())
        });
    }
    None
}
const UNRESOLVED: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "its schema holds a reference that does not resolve here",
);
const MALFORMED_ENCODING: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "an Encoding Object is not an object (OA31-023)",
);
const MALFORMED_CONTENT_TYPE: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "an Encoding Object has a malformed contentType (OA31-078)",
);
const MALFORMED_HEADERS: FormProblem = FormProblem::new(
    RefusalClass::Unusable,
    "an Encoding Object's headers field is not an object (OA31-023)",
);
const PART_SCHEMA: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client does not read the schema of its part",
);
const PART_TYPE: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client cannot choose a media type from the type of its part's schema",
);
const CONTENT_TYPE_LIST: FormProblem = FormProblem::new(
    RefusalClass::CannotBeSent,
    "its Encoding Object declares a contentType list or range (OA31-078)",
);
const NESTED_FORM_FEATURE: &str = "nested form content";
const NESTED_FORM: FormProblem = FormProblem {
    class: Some(RefusalClass::NotSupported),
    message: "the writer does not support nested form content",
    limit: Some(FormLimit::Writer(NESTED_FORM_FEATURE)),
};
const PART_MEDIA_REQUIRED: FormProblem = FormProblem::new(
    RefusalClass::CannotBeSent,
    "its contentType is a list or range, so the binding's partMedia must choose its type (OA31-078)",
);
const PART_MEDIA: &str = "partMedia";
const CLIENT_MEDIA: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client cannot read its contentType as a media type",
);
const PART_CHARSET: &str =
    "its contentType names a charset other than UTF-8, which the client does not write";
const CONFLICTED_DEFAULT: FormProblem = FormProblem::new(
    RefusalClass::CannotBeSent,
    "its schema's type or format constraints give no default media type (OA30-017)",
);

/// The schema the client selects for a media-branch member of a `multipart/form-data` body
/// (`property`, its entry in `properties`), from which it chooses the member's default media
/// type: that entry, or else an `additionalProperties` schema; `Some(None)` when it selects
/// none, and `None` when it refuses the member: a body schema it cannot read ([`composed`]),
/// which it reads for every media-branch member, under the 3.1 kind one with
/// `patternProperties` or `unevaluatedProperties`, whose members it does not resolve, an
/// `additionalProperties` that is neither a schema nor a boolean, and a selected schema it
/// cannot read ([`composed`], [`indexed`]).
fn selected(
    schema: Option<&Value>,
    property: Option<&Value>,
    rules: Rules,
) -> Result<Option<Value>, FormProblem> {
    let Some(schema) = schema else {
        return Ok(None);
    };
    if rules.openapi32 {
        return Ok(property.cloned());
    }
    if composed(schema) {
        return Err(BODY_COMPOSED);
    }
    if !indexed(schema, rules.openapi30, true) {
        return Err(UNINDEXED);
    }
    if !rules.openapi30
        && (schema
            .get("patternProperties")
            .is_some_and(|p| p.members().is_none_or(|mut m| m.next().is_some()))
            || schema.get("unevaluatedProperties").is_some())
    {
        return Err(UNRESOLVED_MEMBERS);
    }
    let read = |chosen: Value| {
        if composed(&chosen) {
            Err(MEMBER_COMPOSED)
        } else if !indexed(&chosen, rules.openapi30, false) {
            Err(UNINDEXED)
        } else {
            Ok(Some(chosen))
        }
    };
    if let Some(property) = property {
        return read(property.clone());
    }
    match schema.get("additionalProperties") {
        Some(additional) if additional.kind() == ValueKind::Object => read(additional),
        Some(additional) if additional.kind() != ValueKind::Boolean => Err(UNINDEXED),
        _ => Ok(None),
    }
}
/// Why the client does not read the schema it selects for a part ([`selected`]).
const BODY_COMPOSED: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the body schema uses a keyword such as allOf or if, which the client does not read for a part",
);
const MEMBER_COMPOSED: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "its schema uses a keyword such as allOf or if, which the client does not read for a part",
);
const UNINDEXED: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the client does not admit the schema it reads for the part",
);
const UNRESOLVED_MEMBERS: FormProblem = FormProblem::new(
    RefusalClass::NotSupported,
    "the body schema uses patternProperties or unevaluatedProperties, which the client does not read for a part",
);

/// Whether the client refuses every fact of a schema it reads for a `multipart/form-data`
/// part, the body schema's included: a `false` schema, and one holding `allOf`, `anyOf`,
/// `oneOf`, `not`, `if`, `then` or `else`, whose facts it does not compose. It refuses such a
/// part after any challenge, so the adapter refuses it before one.
fn composed(schema: &Value) -> bool {
    schema.as_bool() == Some(false)
        || ["allOf", "anyOf", "oneOf", "not", "if", "then", "else"]
            .into_iter()
            .any(|keyword| schema.get(keyword).is_some())
}

/// Whether the client's schema index admits a schema it reads for a `multipart/form-data`
/// part, the Media Type schema (`entry`) included, which it refuses after any challenge
/// otherwise: under the 3.0 kind an object; under the 3.1 kind an object or a boolean, whose
/// `$id`, when present, is a string naming a URI reference with no user information and no
/// fragment, and whose `$anchor` and `$dynamicAnchor` are anchor names. `$schema` may stand
/// only where a resource begins, at the Media Type schema or beside `$id`, and there names a
/// dialect the client reads ([`SchemaProfile::supports_json_schema_dialect`]). The client resolves relative identifiers.
pub(super) fn indexed(schema: &Value, openapi30: bool, entry: bool) -> bool {
    match schema.kind() {
        ValueKind::Object => {}
        ValueKind::Boolean => return !openapi30,
        _ => return false,
    }
    if openapi30 {
        return true;
    }
    let named = |id: &str| {
        fluent_uri::UriRef::parse(id).is_ok_and(|uri| {
            uri.authority().is_none_or(|a| a.userinfo().is_none())
                && uri.fragment().is_none_or(|f| f.as_str().is_empty())
        })
    };
    let resource = match schema.get("$id") {
        None => false,
        Some(id) if id.as_str().is_some_and(named) => true,
        Some(_) => return false,
    };
    // An anchor name: a letter or `_`, then letters, digits, `-`, `_` and `.`.
    let anchor = |name: &str| {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let dialect = schema.get("$schema").is_none_or(|dialect| {
        (entry || resource)
            && dialect
                .as_str()
                .is_some_and(SchemaProfile::supports_json_schema_dialect)
    });
    dialect
        && ["$anchor", "$dynamicAnchor"].into_iter().all(|keyword| {
            schema
                .get(keyword)
                .is_none_or(|a| a.as_str().is_some_and(anchor))
        })
}

/// Whether this schema has a reference. Planning only sees one when it could not be resolved.
pub(crate) fn referenced(schema: &Value, openapi30: bool) -> bool {
    schema.get("$ref").is_some() || (!openapi30 && schema.get("$dynamicRef").is_some())
}

/// How one member is written, from its property schema and Encoding Object, `array` when
/// its value is an array, or `None` when it cannot be sent here with such a value: a
/// property or `items` schema retaining an unresolved reference ([`referenced`]), in multipart in either branch (under the 3.1 kind no body
/// with one is planned at all: see [`Form`]); a `contentType` that is a
/// list, a range or a form, except beside a content coding in form-urlencoded content, which
/// sends the member's own text whatever its `contentType` (ruling R3-13);
/// in multipart a part whose schema declares an excluded content coding ([`coded`]), the property
/// schema's or, for an array value, its `items`' alone, in either branch (rulings R3-11 and
/// R3-12); and in multipart a media-branch member the
/// client refuses whatever its value: one for which `selected`, the schema the client
/// selects ([`selected`]), is `None`, one whose schema for each part ([`client_schema`]) it
/// cannot read or declares a content coding, and one under OAS's default whose part schema's
/// `type` it does not read.
fn member(
    property: Option<&Value>,
    encoding: Option<Value>,
    array: bool,
    rules: Rules,
    conflict: Option<&crate::form_schema::Conflict>,
    chosen_media: Option<&str>,
    selected: impl FnOnce() -> Result<Option<Value>, FormProblem>,
) -> Result<Plan, FormProblem> {
    let Rules {
        multipart,
        openapi30,
        ..
    } = rules;
    // The schema of each part an array member makes: a member whose value is an array,
    // whatever its property schema's `type` (ruling R3-12).
    let array_items = property.filter(|_| array).and_then(|p| p.get("items"));
    // Whether each field or part the member makes declares a content coding: the property
    // schema's own, or for an array value its `items`' alone, whatever `type` either
    // declares, since JSON Schema applies `contentEncoding` to a string and never to an
    // array's items (OA31-084, OA30-019, ruling R3-12, Q299).
    let part_schema = if array {
        array_items.as_ref()
    } else {
        property
    };
    let coded_member = coded(part_schema, openapi30);
    let identity = multipart && !openapi30 && identity_part(part_schema);
    // Without a `contentType` a member that has no default media type cannot be sent, a coded
    // one in multipart too, whose text needs a media type like any other's (OA30-017). An
    // array's items take theirs from `items`, also where the property names no type.
    let property_type = rules.property_type(property);
    let no_default = conflict.is_some_and(|facts| {
        facts.property || (facts.items && array && matches!(property_type, None | Some("array")))
    }) && (encoding.as_ref()).is_none_or(|e| e.get("contentType").is_none());
    if multipart && no_default && !rules.styled(encoding.as_ref()) {
        return Err(CONFLICTED_DEFAULT);
    }
    if multipart && coded_member && !identity {
        return Ok(Plan::Media {
            declared: None,
            kind: Kind::Text,
            client: None,
            style_octets: false,
            frame_binary_string: false,
        });
    }
    let unread = |schema: Option<&Value>| schema.is_some_and(|s| referenced(s, openapi30));
    let unresolved = conflict
        .and_then(|facts| facts.unresolved)
        .unwrap_or(UNRESOLVED);
    if rules.styled(encoding.as_ref()) {
        // A style-branch part's schema is read for its coding alone, so one reached through a
        // reference that remains unresolved cannot be sent in multipart.
        if multipart && (unread(property) || unread(array_items.as_ref())) {
            return Err(unresolved);
        }
        if identity {
            return Ok(Plan::Media {
                declared: None,
                kind: Kind::Octets,
                client: None,
                style_octets: true,
                frame_binary_string: false,
            });
        }
        return encoding.map(Plan::Styled).ok_or(MALFORMED_ENCODING);
    }
    if no_default {
        return Err(CONFLICTED_DEFAULT);
    }
    if unread(property) {
        return Err(unresolved);
    }
    // The client selects a schema for every media-branch part, whatever its media type.
    // A declared `contentType` applies to the member, and to each item of an array.
    // Otherwise an array's items take the media type its `items` schema gives them under an
    // array property schema, and the property schema's own otherwise. Items whose schema
    // declares a coding are their own text in form-urlencoded content whatever the
    // property's `type` (OA31-085, OA30-020, ruling R3-12), so their `items` govern them
    // too.
    let governing = if array && (rules.property_type(property) == Some("array") || coded_member) {
        if unread(array_items.as_ref()) {
            return Err(unresolved);
        }
        array_items.as_ref()
    } else {
        property
    };
    // A member or item whose schema declares a content coding, whatever `type` it declares,
    // is encoded text, which form-urlencoded content sends as its own text, even beside a
    // `contentType`, and never decodes (OA31-085, OA30-019, OA30-020, ruling R3-13): that row
    // changes the representation after choosing a concrete type. A range always needs a choice.
    // Multipart identity codings take the octet path below. The items of an array value under a
    // property schema that declares a coding, but whose `items` declares none, are not
    // such items: they take the member's `contentType`, or the default for that property
    // schema ([`Rules::default_kind`]).
    let (declared, kind, binary_string) = if coded_member && !multipart {
        if chosen_media.is_none()
            && let Some(content_type) = encoding.as_ref().and_then(|e| e.get("contentType"))
            && media::list(content_type.as_str().ok_or(MALFORMED_CONTENT_TYPE)?)
                .iter()
                .any(|entry| Media::parse(entry).is_some_and(|media| media.range()))
        {
            return Err(PART_MEDIA_REQUIRED);
        }
        (None, Kind::Text, false)
    } else {
        let declared = match encoding.as_ref().and_then(|e| e.get("contentType")) {
            Some(declared) => {
                let declared = declared.as_str().ok_or(MALFORMED_CONTENT_TYPE)?;
                let types = media::list(declared);
                if chosen_media.is_none()
                    && (choice_required(&types, multipart)
                        || (rules.openapi32 && !multipart && mixed_nested_forms(&types)))
                {
                    return Err(PART_MEDIA_REQUIRED);
                }
                let text = chosen_media.unwrap_or_else(|| {
                    types
                        .first()
                        .copied()
                        .unwrap_or(declared)
                        .trim_matches([' ', '\t'])
                });
                if rules.openapi32
                    && multipart
                    && !coded_member
                    && let Some(media) = Media::parse(text)
                    && lists::holds_content(&media, multipart)
                    && media.concrete()
                    && media.client_reads()
                {
                    if media.parameter("boundary").is_some() {
                        return Err(lists::NESTED_BOUNDARY);
                    }
                    return Ok(Plan::NestedForm);
                }
                // The URL field has no media header for a boundary. The
                // encoding is excluded even for a writer with nesting support.
                if rules.openapi32
                    && !multipart
                    && let Some(media) = Media::parse(text)
                    && media.concrete()
                    && media.kind() == "multipart"
                {
                    return Err(FormProblem {
                        message: "a URL-encoded field cannot declare a multipart boundary (OA32-030)",
                        class: Some(RefusalClass::Excluded),
                        limit: Some(FormLimit::Rule("OA32-026")),
                    });
                }
                let kind = content_type(text)?;
                // The client parses a part's declared media type more strictly than the
                // kinds read it, and refuses the part after any challenge.
                if multipart && !Media::parse(text).is_some_and(|m| m.client_reads()) {
                    return Err(CLIENT_MEDIA);
                }
                Some((text.to_owned(), kind))
            }
            None => None,
        };
        let (kind, binary_string) = match &declared {
            Some((_, kind)) => (*kind, false),
            None if rules.binary_format_default
                && governing.is_some_and(|s| binary_format(s) && uncoded_string(s)) =>
            {
                (Kind::Octets, true)
            }
            None => (rules.default_kind(governing), false),
        };
        (declared, kind, binary_string)
    };
    if identity {
        // OA31-082 chooses the headers by media. OA31-084 chooses the payload independently.
        let declared = declared.or_else(|| match kind {
            Kind::Octets => None,
            Kind::Json => Some(("application/json".into(), Kind::Json)),
            Kind::Text | Kind::ByValue => Some(("text/plain".into(), Kind::Text)),
        });
        return Ok(Plan::Media {
            declared,
            kind: Kind::Octets,
            client: None,
            style_octets: false,
            frame_binary_string: false,
        });
    }
    // The client reads a schema for each part, which must be one it reads, and refuses a
    // part whose schema declares a content coding, whatever its media type. Under OAS's
    // default it chooses the part's media type from that schema's `type`; whether its choice
    // is the kinds' is decided for each part, by its value ([`client_media`]).
    let client = if multipart && !rules.openapi32 {
        let selected = selected()?;
        let client = client_schema(selected.as_ref(), array, openapi30).ok_or(PART_SCHEMA)?;
        if declared.is_none()
            && client
                .as_ref()
                .is_some_and(|s| client_types(s, openapi30) == ClientTypes::Unread)
        {
            return Err(PART_TYPE);
        }
        client.filter(|_| declared.is_none())
    } else {
        None
    };
    Ok(Plan::Media {
        declared,
        kind,
        client,
        style_octets: false,
        frame_binary_string: binary_string,
    })
}

/// The schema the client reads to choose one part's default media type, from the schema it
/// selects for the member (`selected`): that schema, or for an array value, whose items are
/// each a part, its `items`, whatever its `type`. `Some(None)` when there is none, and the
/// client goes by the value. `None` when the client refuses the parts: under the 3.1 kind
/// an array member with `prefixItems`, whose items it does not type alike, an `items` that
/// is not a schema or that it cannot read ([`composed`], [`indexed`]), under the 3.0 kind a schema whose
/// `format` is not a string, which its coding fact reads for every part, and a schema it
/// cannot read because a reference remains unresolved.
fn client_schema(selected: Option<&Value>, array: bool, openapi30: bool) -> Option<Option<Value>> {
    let Some(selected) = selected else {
        return Some(None);
    };
    let schema = if array {
        if !openapi30 && selected.get("prefixItems").is_some() {
            return None;
        }
        match selected.get("items") {
            None => return Some(None),
            Some(items) if items.kind() == ValueKind::Object => items,
            Some(items) if !openapi30 && items.kind() == ValueKind::Boolean => items,
            Some(_) => return None,
        }
    } else {
        selected.clone()
    };
    if referenced(&schema, openapi30)
        || composed(&schema)
        || !indexed(&schema, openapi30, false)
        || (openapi30 && schema.get("format").is_some_and(|f| f.as_str().is_none()))
    {
        return None;
    }
    Some(Some(schema))
}

/// What a schema's own `type` tells the client of a part's default media type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClientTypes {
    /// A `type` the client does not read: a name outside JSON Schema's seven, a repeated or
    /// empty list, a list under the 3.0 kind, or `null` under the 3.0 kind.
    Unread,
    /// No `type`, or non-null types in different rows of OAS's default table: the client
    /// goes by what it is given.
    Undecided,
    /// Only `null`, for which the default table has no row.
    Null,
    /// The one row the non-null types share.
    Decided(&'static str),
}

/// What `schema`'s own `type` tells the client of its parts' default media type: `string`,
/// `number`, `integer` and `boolean` are `text/plain`, `object` and `array` are
/// `application/json`, and `null` decides nothing. Under the 3.0 kind `type` is one name,
/// and a `string` whose `format` is `binary` or `byte` is `application/octet-stream`.
fn client_types(schema: &Value, openapi30: bool) -> ClientTypes {
    if openapi30
        && schema
            .get("nullable")
            .is_some_and(|n| n.as_bool().is_none())
    {
        return ClientTypes::Unread;
    }
    let Some(declared) = schema.get("type") else {
        return ClientTypes::Undecided;
    };
    let names: Vec<String> = match (declared.as_str(), declared.elements()) {
        (Some(name), _) => vec![name.to_owned()],
        (None, Some(names)) if !openapi30 => {
            match names.map(|n| n.as_str().map(str::to_owned)).collect() {
                Some(names) => names,
                None => return ClientTypes::Unread,
            }
        }
        _ => return ClientTypes::Unread,
    };
    if names.is_empty() || names.iter().collect::<BTreeSet<_>>().len() != names.len() {
        return ClientTypes::Unread;
    }
    let mut decided = None;
    let mut undecided = false;
    for name in &names {
        let media = match name.as_str() {
            "null" if openapi30 => return ClientTypes::Unread,
            "null" => continue,
            "string" | "number" | "integer" | "boolean" => "text/plain",
            "object" | "array" => "application/json",
            _ => return ClientTypes::Unread,
        };
        undecided |= decided.is_some_and(|previous| previous != media);
        decided = Some(media);
    }
    match decided {
        _ if undecided => ClientTypes::Undecided,
        None => ClientTypes::Null,
        Some(_)
            if openapi30
                && names[0] == "string"
                && matches!(format(schema).as_deref(), Some("binary" | "byte")) =>
        {
            ClientTypes::Decided("application/octet-stream")
        }
        Some(media) => ClientTypes::Decided(media),
    }
}

/// The media type the client gives a part sent under OAS's default, from the schema it reads
/// for the part (`schema`, [`client_schema`]) and what it is given (`given`, the value's
/// JSON type, or `None` for octets): the row the schema's types decide, else by what it is
/// given, octets being `application/octet-stream`, an object or array `application/json`,
/// and any other value `text/plain`. `None` when the client refuses the part.
fn client_media(
    schema: Option<&Value>,
    given: Option<ValueKind>,
    openapi30: bool,
) -> Option<&'static str> {
    let by_value = match given {
        None => "application/octet-stream",
        Some(ValueKind::Object | ValueKind::Array) => "application/json",
        Some(_) => "text/plain",
    };
    match schema.map_or(ClientTypes::Undecided, |s| client_types(s, openapi30)) {
        ClientTypes::Unread | ClientTypes::Null => None,
        ClientTypes::Undecided => Some(by_value),
        ClientTypes::Decided(media) => Some(media),
    }
}

/// How a pull projects one declared member of a form body: as its schema says, or as a
/// Base64 string, or an array of them, because it is sent as the octets that string
/// encodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Projected {
    AsDeclared,
    Omitted,
    Base64 {
        nullable: bool,
    },
    Base64Items {
        nullable: bool,
        nullable_items: bool,
    },
}

/// Whether the body schema rules out every value that content of this type takes: an object, or
/// under 3.2 an array of parts, which alone gives parts without names (OA32-042).
pub(crate) fn excludes_body(form: Form<'_>, multipart: bool) -> bool {
    let list = multipart && form.openapi32;
    (form.unnamed || excludes(form, ValueKind::Object))
        && !(list && !excludes(form, ValueKind::Array))
}

/// Whether the resolved body schema admits an object and no array, by its `type` or, without
/// one, by its `properties`.
fn describes_object(schema: &Value) -> bool {
    let Some(ty) = schema.get("type") else {
        return schema.get("properties").is_some();
    };
    let names = |name: &str| {
        ty.as_str() == Some(name)
            || ty
                .elements()
                .is_some_and(|mut types| types.any(|t| t.as_str() == Some(name)))
    };
    names("object") && !names("array")
}

/// Whether the resolved body schema rules out the object OA31-073 needs.
pub(crate) fn excludes_object(form: Form<'_>) -> bool {
    excludes(form, ValueKind::Object)
}

/// Whether the resolved body schema rules out every value of this kind, an object or an array.
fn excludes(form: Form<'_>, kind: ValueKind) -> bool {
    let Some(schema) = form.schema else {
        return false;
    };
    if !form.openapi30
        && (schema.as_bool() == Some(false)
            || schema.get("const").is_some_and(|v| v.kind() != kind))
    {
        return true;
    }
    if schema.get("enum").is_some_and(|v| {
        v.elements()
            .is_some_and(|mut items| items.len() > 0 && items.all(|v| v.kind() != kind))
    }) {
        return true;
    }
    let Some(ty) = schema.get("type") else {
        return false;
    };
    let non_object = |v: &Value| match v.as_str() {
        Some("object") => kind != ValueKind::Object,
        Some("array") => kind != ValueKind::Array,
        Some("string" | "integer" | "number" | "boolean" | "null") => true,
        _ => false,
    };
    non_object(&ty)
        || !form.openapi30
            && ty
                .elements()
                .is_some_and(|mut types| types.len() > 0 && types.all(|t| non_object(&t)))
}
/// How a pull projects each member a form body's schema declares, by name, or `None` when
/// the body is not one a pull offers. In form-urlencoded content that is a body no value can
/// be sent under ([`plan`] refuses every one), and each declared member is projected by how
/// [`member`] writes it, an array-typed one taking an array and another a value that is not,
/// which it can carry even where an array value would refuse (ruling R3-12). In `multipart/form-data` every
/// declared member must also be one a part can carry, its media type one the client
/// chooses: so every member must plan, a style-branch member must name a combination OAS
/// defines under a part name that can be sent, and a media-branch member's name must be one
/// a part can carry. A multipart schema that declares no member, with no `properties` or
/// an empty one, holds only members whose values choose their media types, so the client
/// must select for them a schema it reads ([`selected`]), or every member is refused.
pub(crate) fn projected(form: Form<'_>, multipart: bool) -> Option<FormProjection> {
    projection(form, multipart).ok()
}

#[derive(Default)]
pub(crate) struct FormProjection {
    /// Whether the body is an array of parts (OA32-042).
    pub list: bool,
    pub transfer: Vec<(String, String)>,
    /// Each part header that a declared member's part may go without, after the member, with
    /// its Header Object or the reference to one (OA31-083).
    pub headers_left_out: Vec<(String, String, Value)>,
    pub members: Vec<(String, Projected)>,
    /// String schemas annotated for binary data whose form media defaults to text/plain.
    pub legacy_binary: Vec<String>,
    /// Members sent as files, for which a binding can give a name (OA31-136).
    pub files: Vec<FormFile>,
    /// Parts without names whose Encoding Object declares headers (OA32-043).
    pub unnamed: Vec<lists::Headed>,
    /// Index, deepObject style and required flag of each styled member.
    pub styled_members: Vec<(usize, bool, bool)>,
    pub choices: Vec<PartChoice>,
    pub missing_part_media: Vec<String>,
    pub unusable_members: Vec<(String, Message, crate::Remedy)>,
}

/// A form member sent as a file.
pub(crate) struct FormFile {
    pub name: String,
    /// Whether the member is an array of files.
    pub array: bool,
    /// Whether it goes as `blob` without a name, as a part of octets does.
    pub blob: bool,
}

impl FormFile {
    /// What a pull says of the name, in the words of the header that carries it. `member` is a
    /// free name for the operation's input member that would hold it, and `beside` the slot that
    /// gives the file.
    pub fn message(&self, member: &str, beside: &str) -> String {
        let (name, member) = (quoted(&self.name), quoted(member));
        let (sent, names, value) = if self.array {
            (
                "as files, each",
                "the files' own names",
                "an array of one string or null per file",
            )
        } else {
            ("as a file", "the file's own name", "a string")
        };
        let filename = if self.blob {
            "with filename=\"blob\""
        } else {
            "without a filename"
        };
        format!(
            "The multipart member {name} is sent {sent} {filename} in its Content-Disposition. To send {names}, add the member {member}, {value}, to the operation's input, and \"filename\": {{{name}: {member}}} beside \"{beside}\" in the binding's input (OA31-136). A quotation mark or a backslash in a name needs a backslash before it."
        )
    }
}

#[derive(Clone)]
pub(crate) struct PartChoice {
    multipart: bool,
    whole_query: bool,
    pub name: String,
    pub media: String,
    pub other: Vec<String>,
}

impl PartChoice {
    /// The member of the binding data that makes this choice.
    pub fn place(&self) -> &'static str {
        choices_place(self.whole_query)
    }
    pub fn message(&self) -> Message {
        message!(
            "Pull chose {:?} for the {} member {:?}. The binding's {} can also choose from {} ({}).",
            &self.media,
            Message::from(match (self.whole_query, self.multipart) {
                (true, _) => "whole-query",
                (_, true) => "multipart",
                _ => "form",
            }),
            &self.name,
            Message::from(self.place()),
            Message::list(&self.other),
            Message::from(choices_rule(self.whole_query))
        )
    }
}

/// Why no body is offered under a form ([`projected`]), as a pull's report says it: the
/// member at fault and why it cannot be sent here, or why the form as a whole cannot.
/// `None` when a body is offered. The remedy is another implementation, or the description
/// where it gives a member no media type, and is `None` where the kind rules the member out.
pub(crate) fn unprojected(form: Form<'_>, multipart: bool) -> Option<Unprojected> {
    let kind = if multipart { "multipart" } else { "form" };
    let mut remedy = Some(crate::Remedy::implementation("the declared form"));
    let conflicts = form.conflicts;
    let (member, why) = match projection(form, multipart).err()? {
        ProjectionProblem::Body(why) => (None, why),
        ProjectionProblem::Member(name, why) => {
            // No implementation can choose that member's media type.
            if why.starts_with(CONFLICTED_DEFAULT.message)
                && let Some(facts) = conflicts.and_then(|conflicts| conflicts.get(&name))
            {
                remedy = Some(crate::Remedy::description(facts.at.clone()));
            }
            (Some(name), why)
        }
        ProjectionProblem::Excluded(name, why) => {
            remedy = None;
            (Some(name), why)
        }
        ProjectionProblem::Unread(why, setting) => {
            remedy = Some(crate::Remedy::implementation_limit(setting));
            (None, why)
        }
        ProjectionProblem::MissingPartMedia(name) => {
            (Some(name), PART_MEDIA_REQUIRED.message.into())
        }
        ProjectionProblem::MisplacedDialect(at) => (
            None,
            crate::form_schema::dialect_message(&at.location().pointer),
        ),
    };
    if why.starts_with("The ") {
        return Some((why, remedy));
    }
    let mut message = message!("The {}", Message::from(kind));
    if let Some(name) = member {
        message = message.fixed(" member ").value(quoted(&name));
    } else {
        message.push_str(" body");
    }
    let message = message.fixed(" cannot be sent here: ").part(&why);
    Some((message.fixed("."), remedy))
}
pub(crate) type Unprojected = (Message, Option<crate::Remedy>);

enum ProjectionProblem {
    Body(Message),
    Member(String, Message),
    /// A part that the kind rules out, whatever the implementation.
    Excluded(String, Message),
    /// A member of which too little is known, by the limit that ended the reading.
    Unread(Message, &'static str),
    MissingPartMedia(String),
    MisplacedDialect(Value),
}

impl ProjectionProblem {
    fn schema(
        problem: FormProblem,
        schema: Option<&Value>,
        property: Option<(&str, &Value)>,
        array: bool,
        rules: Rules,
    ) -> Self {
        match misplaced_part_dialect(problem, schema, property.map(|(_, v)| v), array, rules) {
            Some(at) => Self::MisplacedDialect(at),
            None => match property {
                Some((name, _)) => Self::Member(name.to_owned(), problem.message.into()),
                None => Self::Body(problem.message.into()),
            },
        }
    }
}

/// [`projected`], or the member at fault, when one is, and why no body is offered.
fn projection(form: Form<'_>, multipart: bool) -> Result<FormProjection, ProjectionProblem> {
    if form.takes_list(multipart) {
        return lists::projection(form);
    }
    if excludes_object(form) {
        return Err(ProjectionProblem::Body(
            "its schema admits no object (OA31-073)".into(),
        ));
    }
    let (rules, schema, properties) =
        readable(form, multipart).map_err(|why| ProjectionProblem::Body(why.message))?;
    let mut out = FormProjection::default();
    let encodings = form.encoding.and_then(Value::members).into_iter().flatten();
    for (name, entry) in encodings.filter(|_| multipart) {
        // An entry for no member makes no part.
        if properties.as_ref().and_then(|p| p.get(name)).is_none() {
            continue;
        }
        let headers = entry.get("headers");
        for (header, declaration) in headers
            .as_ref()
            .and_then(Value::members)
            .into_iter()
            .flatten()
        {
            if !header.eq_ignore_ascii_case("content-type") {
                (out.headers_left_out).push((name.into(), header.into(), declaration));
            }
        }
    }
    if form.openapi32 {
        out.unnamed = lists::headed(form, multipart);
        // An Encoding Object also applies to a member that only a pattern covers (OA32-020).
        for (name, entry) in form.encoding.and_then(Value::members).into_iter().flatten() {
            let declared = properties.as_ref().and_then(|p| p.get(name));
            if declared.is_none() && lacks_choice(form, name, &entry, rules) {
                out.missing_part_media.push(name.to_owned());
            }
        }
    }
    let declared = match properties.as_ref().map(Value::members) {
        Some(Some(declared)) if declared.len() > 0 => declared,
        Some(None) if multipart => {
            return Err(ProjectionProblem::Body(
                "its schema's properties is not an object".into(),
            ));
        }
        Some(None) => return Ok(out),
        // With no member declared, every member a body holds is one whose value chooses its
        // media type, so in multipart the client must select a schema it reads for it.
        _ => {
            if multipart && !form.openapi32 {
                let additional = selected(schema, None, rules)
                    .map_err(|why| ProjectionProblem::schema(why, schema, None, false, rules))?;
                let array = rules.property_type(additional.as_ref()) == Some("array");
                member(None, None, array, rules, None, None, || Ok(additional))
                    .map_err(|why| ProjectionProblem::schema(why, schema, None, array, rules))?;
            }
            return Ok(out);
        }
    };
    let mut can_send_part = false;
    let mut unsendable = None;
    for (name, property) in declared {
        let excluded =
            |why: ValueProblem| ProjectionProblem::Excluded(name.to_owned(), why.message);
        let encoding = form.encoding.and_then(|e| e.get(name));
        let property_type = rules.property_type(Some(&property));
        let array = property_type == Some("array");
        let conflict = form.conflicts.and_then(|conflicts| conflicts.get(name));
        if let Some(issue) = conflict.and_then(|facts| facts.identity_issue.as_ref()) {
            if requires_member(schema, name) {
                return Err(ProjectionProblem::Member(
                    name.to_owned(),
                    issue.message.clone(),
                ));
            }
            out.members.push((name.to_owned(), Projected::Omitted));
            out.unusable_members.push((
                name.to_owned(),
                issue.message.clone(),
                issue.remedy.clone(),
            ));
            continue;
        }
        let authored = form
            .part_media
            .and_then(|parts| parts.get(name)?.as_str())
            .filter(|_| form.takes_choice(name, multipart));
        let choice = if authored.is_none() {
            first_part_media(name, encoding.as_ref(), rules)
        } else {
            None
        };
        let chosen = authored
            .as_deref()
            .or(choice.as_ref().map(|part| part.media.as_str()));
        let range_only = encoding
            .as_ref()
            .is_some_and(|entry| lacks_choice(form, name, entry, rules));
        // The media type of encoded text, which a part carries as it is (OA31-084).
        let mut coded_media = None;
        if range_only && property_type != Some("null") {
            out.missing_part_media.push(name.to_owned());
        } else if multipart && let Some(coding) = transfer(Some(&property), form.openapi30, array) {
            out.transfer.push((name.into(), coding));
            if !rules.styled(encoding.as_ref()) {
                let declared = || {
                    encoding
                        .as_ref()?
                        .get("contentType")?
                        .as_str()
                        .map(Into::into)
                };
                let media: Option<String> = chosen.map(Into::into).or_else(declared);
                coded_media = Some(media.unwrap_or_else(|| "application/octet-stream".into()));
            }
        }
        // A field of a sequence type is written from an array (OA32-041), which this
        // implementation does not send in a named one. Encoded text is its own.
        let coding = form.codings.and_then(|codings| codings.get(name));
        let own = coding.map_or(Ok(false), |coding| coding.says(array, multipart));
        let sequence = (rules.openapi32 && own != Ok(true) && !rules.styled(encoding.as_ref()))
            .then(|| {
                let declared = encoding.as_ref()?.get("contentType")?;
                let media = chosen.or(declared.as_str())?;
                sequence(&Media::parse(media)?).then(|| media.to_owned())
            })
            .flatten();
        let plan = member(
            Some(&property),
            encoding,
            array,
            rules,
            conflict,
            chosen,
            || selected(schema, Some(&property), rules),
        );
        let projected = match plan {
            Ok(_) if multipart && !part_name(name) => {
                return Err(excluded(part_name_problem(name)));
            }
            Ok(Plan::NestedForm) => Projected::AsDeclared,
            // Each item of an array takes the style by itself (OA32-019).
            Ok(Plan::Styled(encoding))
                if form.openapi32
                    && deep_object(&encoding)
                    && match property_type {
                        Some("array") => (property.get("items").as_ref())
                            .and_then(|items| rules.property_type(Some(items)))
                            .is_some_and(|ty| ty != "object"),
                        ty => ty.is_some_and(|ty| ty != "object"),
                    } =>
            {
                let why = message!(
                    "The form member {:?} uses deepObject, which takes an object, and its schema admits none (OA32-031).",
                    name
                );
                if requires_member(schema, name) {
                    return Err(ProjectionProblem::Member(name.to_owned(), why));
                }
                let remedy = crate::Remedy::description(property.location().pointer);
                out.unusable_members.push((name.to_owned(), why, remedy));
                Projected::Omitted
            }
            Ok(Plan::Styled(encoding)) => {
                let required = requires_member(schema, name);
                out.styled_members
                    .push((out.members.len(), deep_object(&encoding), required));
                Projected::AsDeclared
            }
            Ok(Plan::Media {
                kind,
                declared,
                style_octets,
                ..
            }) => {
                if let Some(media) = sequence {
                    let limit = own.err();
                    let why = match limit {
                        Some(setting) => message!(
                            "The form member {:?} has the media type {}, a sequence of items, and is sent only as encoded text (OA32-041). Whether its schemas declare a coding takes more reading than {} allows.",
                            name,
                            media,
                            Message::from(setting)
                        ),
                        None => message!(
                            "The form member {:?} has the media type {}, a sequence of items, which this implementation does not send in a named field (OA32-041).",
                            name,
                            media
                        ),
                    };
                    let problem = |why| match limit {
                        Some(setting) => ProjectionProblem::Unread(why, setting),
                        None => ProjectionProblem::Member(name.to_owned(), why),
                    };
                    if requires_member(schema, name) {
                        return Err(problem(why));
                    }
                    if multipart {
                        unsendable.get_or_insert(problem(why.clone()));
                    }
                    let remedy = limit.map_or_else(
                        || crate::Remedy::implementation("a sequence of items in a named field"),
                        crate::Remedy::implementation_limit,
                    );
                    out.unusable_members.push((name.to_owned(), why, remedy));
                    out.members.push((name.to_owned(), Projected::Omitted));
                    // It makes no part to say anything of.
                    out.headers_left_out.retain(|(field, ..)| field != name);
                    out.transfer.retain(|(field, _)| field != name);
                    continue;
                }
                if multipart
                    && kind != Kind::Octets
                    && let Some((media, _)) = &declared
                    && !client_part_charset(media)
                {
                    let text = Media::parse(media).filter(|m| m.row() == crate::media::Row::Text);
                    return Err(text
                        .and_then(|m| crate::content::charset(m.parameter("charset"), true, true))
                        .map_or_else(
                            || ProjectionProblem::Member(name.into(), PART_CHARSET.into()),
                            excluded,
                        ));
                }
                let media =
                    (coded_media.as_deref()).or(declared.as_ref().map(|(media, _)| media.as_str()));
                let blob = match &coded_media {
                    Some(media) => matches!(content_type(media), Ok(Kind::Octets)),
                    None => kind == Kind::Octets,
                };
                // A part serialized by style takes no name (OA31-136).
                if multipart && !style_octets && (blob || media.is_some_and(file_media)) {
                    out.files.push(FormFile {
                        name: name.to_owned(),
                        array,
                        blob,
                    });
                }
                match kind {
                    Kind::Octets if array => Projected::Base64Items {
                        nullable: rules.nullable(&property),
                        nullable_items: property
                            .get("items")
                            .map_or(!rules.openapi30, |i| rules.nullable(&i)),
                    },
                    Kind::Octets => Projected::Base64 {
                        nullable: rules.nullable(&property),
                    },
                    Kind::Text if !rules.openapi30 && declared.is_none() => {
                        let schema = if array {
                            property.get("items")
                        } else {
                            Some(property)
                        };
                        if schema.is_some_and(|s| {
                            (s.get("contentMediaType").is_some() || binary_format(&s))
                                && uncoded_string(&s)
                        }) {
                            out.legacy_binary.push(name.to_owned());
                            if multipart {
                                out.files.push(FormFile {
                                    name: name.to_owned(),
                                    array,
                                    blob: false,
                                });
                            }
                        }
                        Projected::AsDeclared
                    }
                    _ => Projected::AsDeclared,
                }
            }
            Err(why)
                if why.message == PART_MEDIA_REQUIRED.message
                    && !requires_member(schema, name)
                    && range_only =>
            {
                unsendable.get_or_insert(ProjectionProblem::MissingPartMedia(name.to_owned()));
                out.members.push((name.to_owned(), Projected::AsDeclared));
                continue;
            }
            // A body can leave the member out (OA30-017).
            Err(why)
                if why.message == CONFLICTED_DEFAULT.message && !requires_member(schema, name) =>
            {
                let at = conflict.map(|facts| facts.at.clone()).unwrap_or_default();
                out.unusable_members.push((
                    name.to_owned(),
                    "Its schema gives no default media type, and its Encoding Object no contentType (OA30-017).".into(),
                    crate::Remedy::description(at),
                ));
                out.members.push((name.to_owned(), Projected::Omitted));
                // It makes no part to say anything of.
                out.transfer.retain(|(field, _)| field != name);
                out.headers_left_out.retain(|(field, ..)| field != name);
                unsendable.get_or_insert(ProjectionProblem::Member(
                    name.to_owned(),
                    why.message.into(),
                ));
                continue;
            }
            Err(why) if multipart => {
                return Err(ProjectionProblem::schema(
                    why,
                    schema,
                    Some((name, &property)),
                    array,
                    rules,
                ));
            }
            Err(_) => Projected::AsDeclared,
        };
        can_send_part |= property_type != Some("null");
        out.members.push((name.to_owned(), projected));
        out.choices.extend(choice);
    }
    if !can_send_part && let Some(why) = unsendable {
        return Err(why);
    }
    Ok(out)
}

/// Whether a declared `contentType` says a text part is a file, such as `text/csv`: one that
/// is neither JSON nor `text/plain`, which plain form values have too.
fn file_media(media: &str) -> bool {
    Media::parse(media).is_some_and(|m| !m.json() && !m.is("text", "plain"))
}

pub(crate) fn requires_member(schema: Option<&Value>, name: &str) -> bool {
    schema.and_then(|s| s.get("required")).is_some_and(|r| {
        r.elements()
            .is_some_and(|mut names| names.any(|n| n.as_str() == Some(name)))
    })
}

fn needs_part_media(types: &[&str]) -> bool {
    types.len() > 1
        || types
            .first()
            .is_some_and(|text| Media::parse(text).is_some_and(|m| m.range()))
}

/// In a 3.2 URL field, a nested URL form has a representation and multipart
/// has no place for its boundary. Neither gets a simple content_type here.
/// The order of those alternatives cannot select one of them (OA31-078).
fn mixed_nested_forms(types: &[&str]) -> bool {
    if types.len() < 2 {
        return false;
    }
    let mut form = false;
    let mut multipart = false;
    for text in types {
        if let Some(media) = Media::parse(text).filter(Media::concrete) {
            form |= media.is("application", "x-www-form-urlencoded");
            multipart |= media.kind() == "multipart";
            if form && multipart {
                return true;
            }
        }
    }
    false
}

fn choice_required(types: &[&str], multipart: bool) -> bool {
    if multipart {
        return needs_part_media(types);
    }
    if types
        .iter()
        .any(|t| Media::parse(t).is_some_and(|m| m.range()))
    {
        return true;
    }
    let mut rows = types.iter().map(|t| content_type(t).ok());
    rows.next()
        .is_some_and(|first| rows.any(|row| row != first))
}

fn first_part_media(name: &str, encoding: Option<&Value>, rules: Rules) -> Option<PartChoice> {
    if rules.styled(encoding) {
        return None;
    }
    let declared = encoding?.get("contentType")?;
    let types = media::list(declared.as_str()?);
    if !choice_required(&types, rules.multipart) {
        return None;
    }
    let (chosen, media) = types.iter().enumerate().find(|(_, text)| {
        Media::parse(text).is_some_and(|m| m.concrete() && !text.contains('*'))
    })?;
    let other = types
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != chosen)
        .map(|(_, text)| text.trim_matches([' ', '\t']).to_owned())
        .collect();
    Some(PartChoice {
        multipart: rules.multipart,
        whole_query: rules.whole_query,
        name: name.to_owned(),
        media: media.trim_matches([' ', '\t']).to_owned(),
        other,
    })
}

fn valid_content_type(declared: &Value) -> bool {
    declared.as_str().is_some_and(|text| {
        media::list(text)
            .iter()
            .all(|media| Media::parse(media).is_some())
    })
}

/// The first malformed media-branch contentType makes the request body unusable.
pub(crate) fn malformed_content_type(
    form: Form<'_>,
    multipart: bool,
) -> Option<(Message, crate::Remedy)> {
    let rules = form.rules(multipart);
    (form.encoding.and_then(Value::members)?).find_map(|(name, entry)| {
        let declared = entry
            .get("contentType")
            .filter(|_| !rules.styled(Some(&entry)))?;
        (!valid_content_type(&declared)).then(|| {
            let cause = match declared.as_str() {
                None => "must be a string",
                Some(text) if text.contains(['\r', '\n']) => "contains CR or LF",
                Some(_) => "contains a malformed media type",
            };
            (
                message!(
                    "The form member {:?} has a contentType that {} (OA31-078).",
                    name,
                    Message::from(cause)
                ),
                crate::Remedy::description(declared.location().pointer),
            )
        })
    })
}

/// Check all entries, including those of absent members.
pub(crate) fn check_choices(
    form: Form<'_>,
    multipart: bool,
    parts: JsonRef<'_>,
) -> Result<(), crate::stop::Stop> {
    for (name, choice) in part_entries(Some(parts)) {
        if let Err(why) = check_part_media(form, multipart, &name, &choice) {
            return Err(crate::stop::refused_because(
                "part-media-unmatched",
                why,
                crate::Remedy::binding_data(format!(
                    "/{}/{}",
                    choices_place(form.whole_query),
                    crate::request::pointer_token(&name)
                )),
            ));
        }
    }
    Ok(())
}

impl Form<'_> {
    pub(crate) fn takes_choice(self, name: &str, multipart: bool) -> bool {
        self.encoding
            .and_then(|e| e.get(name))
            .filter(|e| !self.rules(multipart).styled(Some(e)))
            .and_then(|e| e.get("contentType"))
            .is_some_and(|v| {
                v.as_str()
                    .is_some_and(|s| needs_part_media(&media::list(s)))
            })
    }
}

/// Check a well-formed binding choice against the selected Media Type Object, including
/// when that member is absent from the request's value. A choice names a position where that
/// object declares positions (OA32-042).
pub(crate) fn check_part_media(
    form: Form<'_>,
    multipart: bool,
    name: &str,
    choice: &MediaChoice<'_>,
) -> Result<(), Message> {
    let rules = form.rules(multipart);
    let positions = form.positional();
    let place = choices_place(form.whole_query);
    let rule = if positions {
        "OA32-042"
    } else {
        choices_rule(form.whole_query)
    };
    let encoding = form.keyed(name);
    let declared = encoding
        .as_ref()
        .filter(|e| !rules.styled(Some(e)))
        .and_then(|e| e.get("contentType"));
    let types = declared
        .as_ref()
        .and_then(Value::as_str)
        .map(media::list)
        .unwrap_or_default();
    if choice.nested() {
        lists::check_nested(encoding.as_ref(), choice, &types, rules).map_err(|why| {
            message!(
                "The binding's {} choice for {:?} {}",
                Message::from(place),
                name,
                why
            )
        })?;
    } else if !needs_part_media(&types) {
        return Err(message!(
            "The binding's {} names {:?}, which is no {} with a contentType list or range ({}).",
            Message::from(place),
            name,
            Message::from(if positions { "position" } else { "form member" }),
            Message::from(rule)
        ));
    }
    // Without a type that a list or range needs, the choice is not made (OA32-030).
    let Some(media) = choice.media() else {
        return Ok(());
    };
    let chosen = Media::parse(&media).expect("validated partMedia");
    if types
        .iter()
        .filter_map(|text| Media::parse(text))
        .any(|declared| declared.matches_part(&chosen))
    {
        return Ok(());
    }
    Err(message!(
        "The binding's {} choice {:?} matches no declared contentType of {:?} ({}).",
        Message::from(place),
        &*media,
        name,
        Message::from(rule)
    ))
}

/// Why a whole-query member whose nested content needs choices is not sent.
pub(crate) fn query_nested_form(name: &str) -> Stop {
    crate::stop::classified(
        "body-unsendable",
        message!(
            "This writer cannot apply nested partMedia or arrayFormat choices inside whole-query member {:?}.",
            name
        ),
        NESTED_FORM.class,
        crate::Remedy::implementation(NESTED_FORM_FEATURE),
    )
}

/// The member of the binding data that chooses the types of a form's members, for a form that
/// is the whole query or for a body's.
fn choices_place(whole_query: bool) -> &'static str {
    if whole_query {
        QUERY_PART_MEDIA
    } else {
        PART_MEDIA
    }
}

fn choices_rule(whole_query: bool) -> &'static str {
    if whole_query {
        "OA32-014, OA31-078"
    } else {
        "OA31-078"
    }
}

/// Which form rules a body is written under: its media type, and whether it is read under
/// the 3.0 kind.
#[derive(Clone, Copy)]
struct Rules {
    multipart: bool,
    openapi30: bool,
    binary_format_default: bool,
    openapi32: bool,
    whole_query: bool,
    unnamed: bool,
}
impl Form<'_> {
    fn rules(self, multipart: bool) -> Rules {
        Rules {
            multipart,
            openapi30: self.openapi30,
            binary_format_default: self.binary_format_default,
            openapi32: self.openapi32,
            whole_query: self.whole_query,
            unnamed: self.unnamed,
        }
    }
}
impl Rules {
    fn nullable(self, schema: &Value) -> bool {
        if self.openapi30 {
            schema
                .get("nullable")
                .is_some_and(|v| v.as_bool() == Some(true))
        } else {
            // OA31-079 may leave the wire type open. Pull also checks the authored
            // assertions before including null in an octet input.
            schema.as_bool() != Some(false)
                && schema.get("type").is_none_or(|t| {
                    t.as_str() == Some("null")
                        || t.elements()
                            .is_some_and(|mut names| names.any(|v| v.as_str() == Some("null")))
                })
        }
    }
    /// Whether an Encoding Object puts its member in the style branch: it sets `style`,
    /// `explode` or `allowReserved` (OA31-076, OA30-014), except in a 3.0 multipart body,
    /// where all three are ignored and every member takes the media branch (OA30-015), and in
    /// a part without a name (OA32-042).
    fn styled(self, encoding: Option<&Value>) -> bool {
        !(self.openapi30 && self.multipart || self.unnamed)
            && encoding.is_some_and(|e| {
                e.get("style").is_some()
                    || e.get("explode").is_some()
                    || e.get("allowReserved").is_some()
            })
    }
    /// A property schema's one type name: under the 3.1 kind one name or one beside
    /// `"null"` (OA31-079); under the 3.0 kind its `type` string when it names one of OAS
    /// 3.0's six types, `nullable` changing nothing (OA30-017). `None` for any other type
    /// form or none.
    fn property_type(self, property: Option<&Value>) -> Option<&'static str> {
        let name = if self.openapi30 {
            property?.get("type")?.as_str().map(str::to_owned)
        } else {
            property_type(property)
        }?;
        [
            "object", "array", "string", "number", "integer", "boolean", "null",
        ]
        .into_iter()
        .find(|known| *known == name && !(self.openapi30 && *known == "null"))
    }
    /// OAS's default media type for a member's property schema, by the first row that
    /// matches, as its kind. A member or item whose own schema declares a content coding is
    /// its own text in form-urlencoded content and never a multipart part ([`member`],
    /// [`coded`]), so a coded schema reaches this only as the property schema of an array
    /// value whose `items` declares no coding. Under the 3.1 kind (OA31-078): `object` is
    /// JSON; `string` with `contentEncoding` is octets; `string`, `number`, `integer` or
    /// `boolean` is text; any other schema present without `type` is octets; none, or another
    /// type form, follows the value. Under the 3.0 kind (OA30-016): `object` is JSON;
    /// `string` with `format` `binary` or `byte` is octets; `string`, `number`, `integer` or
    /// `boolean` is text; none, no `type`, or one naming no other row follows the value.
    /// `array` is decided per item by the caller.
    fn default_kind(self, property: Option<&Value>) -> Kind {
        let Some(property) = property else {
            return Kind::ByValue;
        };
        match self.property_type(Some(property)) {
            Some("object") => Kind::Json,
            Some("string")
                if self.openapi30
                    && matches!(format(property).as_deref(), Some("binary" | "byte")) =>
            {
                Kind::Octets
            }
            Some("string") if !self.openapi30 && property.get("contentEncoding").is_some() => {
                Kind::Octets
            }
            Some("string" | "number" | "integer" | "boolean") => Kind::Text,
            Some(_) => Kind::ByValue,
            None if !self.openapi30 && property.get("type").is_none() => Kind::Octets,
            None => Kind::ByValue,
        }
    }
}

/// OA31-078 reads the binary annotation on a string, after OA31-079 schema inspection.
fn binary_format(schema: &Value) -> bool {
    schema
        .get("format")
        .is_some_and(|f| f.as_str() == Some("binary"))
}

fn uncoded_string(schema: &Value) -> bool {
    schema.get("contentEncoding").is_none()
        && property_type(Some(schema)).as_deref() == Some("string")
}

/// A 3.0 Schema Object's `format`, when it is a string.
fn format(property: &Value) -> Option<String> {
    property
        .get("format")
        .and_then(|f| f.as_str().map(str::to_owned))
}

/// Whether a part's schema declares a content coding, whatever its `type`: `contentEncoding`
/// under the 3.1 kind (OA31-084), `format: byte` under the 3.0 kind (OA30-019). Such a part
/// is excluded from multipart unless it declares an identity coding. A coded field is its own text in
/// `application/x-www-form-urlencoded`, whatever its `contentType` (OA31-085, OA30-020,
/// ruling R3-13).
fn coded(schema: Option<&Value>, openapi30: bool) -> bool {
    schema.is_some_and(|s| {
        if openapi30 {
            format(s).as_deref() == Some("byte")
        } else {
            s.get("contentEncoding").is_some()
        }
    })
}

fn transfer(property: Option<&Value>, openapi30: bool, array: bool) -> Option<String> {
    let schema = property?;
    let items = schema.get("items");
    let part = if array { items.as_ref()? } else { schema };
    if openapi30 {
        return (format(part).as_deref() == Some("byte")).then(|| "base64".into());
    }
    let coding = part.get("contentEncoding")?;
    (!identity_coding(&coding))
        .then(|| coding.as_str().map(str::to_owned))
        .flatten()
}

/// The media type a binding's `choices` give the form member `name`.
pub(crate) fn chosen<'c>(
    choices: &'c [(Cow<'_, str>, Cow<'_, str>)],
    name: &str,
) -> Option<&'c str> {
    let (_, choice) = choices.iter().find(|(part, _)| part == name)?;
    Some(choice)
}

/// What a request says of a form's parts beside their values.
#[derive(Default)]
pub(crate) struct Details<'n> {
    pub names: Option<&'n FileNames>,
    pub nested: lists::Nested,
}

/// OA32-014 uses the same form fields as a body, including one chosen
/// representation per array item. The builder copies the parts before return.
pub(crate) fn send_fields<'a>(
    input: dynamic_openapi_client::RequestBuilder,
    query: Option<&str>,
    fields: &[(String, Value)],
    choices: impl Fn(&str) -> Option<&'a str>,
    details: Details<'_>,
    formats: Option<JsonRef<'_>>,
    openapi32: bool,
) -> dynamic_openapi_client::RequestBuilder {
    let Details { names, mut nested } = details;
    let location = if query.is_some() {
        "querystring"
    } else {
        "body"
    };
    let parts: Vec<_> = fields
        .iter()
        .map(|(name, value)| {
            let media = choices(name);
            let given = names.and_then(|names| names.get(name)).map(|n| &n.given);
            let given = match given {
                Some(Names::Items(given)) => given.as_slice(),
                _ => &[],
            };
            if media.is_none() && given.is_empty() {
                return None;
            }
            let filename = |index: usize| given.get(index)?.as_deref();
            Some(
                value
                    .elements()?
                    .enumerate()
                    .filter(|(_, v)| openapi32 || v.kind() != ValueKind::Null)
                    .map(|(index, v)| described(Part::value(v), media, filename(index)))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let fields = fields.iter().zip(&parts).map(|((name, value), parts)| {
        let filename = match names.and_then(|names| names.get(name)).map(|n| &n.given) {
            Some(Names::One(filename)) => Some(filename.as_str()),
            _ => None,
        };
        let field = match (parts, choices(name)) {
            _ if let Some(parts) = nested.remove(name) => {
                nested_field(name, value, parts, names.and_then(|names| names.get(name)))
            }
            (Some(items), _) => FormField::parts(name.as_str(), items),
            // OA32-030 retains OA31-080's null omission even for an explicit
            // media choice. Leave a null as a plain field for the encoder.
            (None, media)
                if (media.is_some() || filename.is_some()) && value.kind() != ValueKind::Null =>
            {
                let part = described(Part::value(value.clone()), media, filename);
                FormField::part(name.as_str(), part)
            }
            _ => FormField::exact(name.as_str(), value.clone()),
        };
        let field = if openapi32 {
            field.named_properties()
        } else {
            field
        };
        match crate::formats::get(formats, location, name) {
            Some(format) => field.array_format(format),
            None => field,
        }
    });

    match query {
        Some(name) => input.querystring_fields(name, fields),
        None => input.form_fields(fields),
    }
}

/// A field whose parts hold nested content, each with the file name given for it.
fn nested_field<'a>(
    name: &'a str,
    value: &Value,
    parts: Vec<Part<'static>>,
    given: Option<&crate::request::FileName>,
) -> FormField<'a> {
    let filename = |index: usize| match given.map(|name| &name.given) {
        Some(Names::One(name)) => Some(name.to_owned()),
        Some(Names::Items(names)) => names.get(index)?.to_owned(),
        None => None,
    };
    let mut parts = (parts.into_iter().enumerate()).map(|(index, part)| match filename(index) {
        Some(filename) => part.filename(filename),
        None => part,
    });
    match parts.next() {
        Some(part) if value.kind() != ValueKind::Array => FormField::part(name, part),
        first => FormField::owned_parts(name, first.into_iter().chain(parts).collect()),
    }
}

/// A part with the media type and the file name chosen for it, if any.
fn described<'a>(part: Part<'a>, media: Option<&'a str>, filename: Option<&'a str>) -> Part<'a> {
    let part = match media {
        Some(media) => part.media_type(media),
        None => part,
    };
    match filename {
        Some(filename) => part.filename(filename),
        None => part,
    }
}

/// The name given for each part of member `name`, in the order of [`items`].
fn part_names<'n>(
    names: Option<&'n FileNames>,
    name: &str,
    value: JsonRef<'n>,
) -> impl Iterator<Item = Option<&'n str>> + use<'n> {
    let given = names.and_then(|names| names.get(name)).map(|n| &n.given);
    let (one, items) = match given {
        Some(Names::One(name)) => (Some(Some(name.as_str())), None),
        Some(Names::Items(names)) => (None, value.elements().map(|items| items.zip(names))),
        None => (None, None),
    };
    let items = (items.into_iter().flatten())
        .filter(|(item, _)| item.kind() != JsonKind::Null)
        .map(|(_, name)| name.as_deref());
    one.into_iter().chain(items)
}

const ASCII_NAME: &str = "it is not ASCII, and the form's _charset_ is US-ASCII (OA31-074)";
const STYLED_NAME: &str = "the member's Encoding Object sets style, explode or allowReserved, so it is sent as a form value and not as a file";

/// Refuse a file name the form cannot carry (OA31-136): one whose member gives no part or is
/// serialized by style, one string for an array member or an array for any other, or an array
/// that does not match the member's items. A US-ASCII form takes ASCII names (OA31-074).
pub(crate) fn check_file_names(
    names: &FileNames,
    body: JsonRef<'_>,
    form: Form<'_>,
) -> Result<(), Stop> {
    if form.openapi32 && body.kind() == JsonKind::Array {
        return lists::check_item_names(names, body, form);
    }
    // The form's own reader refuses a body that is not an object.
    if body.kind() != JsonKind::Object {
        return Ok(());
    }
    let rules = form.rules(true);
    let ascii = (body.get("_charset_").and_then(|charset| charset.as_str()))
        .is_some_and(|charset| charset.eq_ignore_ascii_case("us-ascii"));
    for (member, name) in names.iter() {
        if ascii && !name.ascii() {
            return Err(name.refused(member, ASCII_NAME));
        }
        let encoding = form.encoding.and_then(|e| e.get(member));
        let value = body.get(member).filter(|v| v.kind() != JsonKind::Null);
        let items = value.and_then(|v| v.elements());
        let why = match (&name.given, value) {
            (Names::Items(names), None) if names.iter().all(Option::is_none) => continue,
            (_, None) => "the body has no value for that member",
            (_, Some(_)) if rules.styled(encoding.as_ref()) => STYLED_NAME,
            (Names::One(_), Some(_)) if items.is_some() => {
                "the member is an array, which takes an array of one name or null per item"
            }
            (Names::Items(_), Some(_)) if items.is_none() => {
                "the member is one file, which takes one string"
            }
            (Names::One(_), Some(_)) => continue,
            (Names::Items(names), Some(_)) => {
                let items: Vec<_> = items.into_iter().flatten().map(|v| v.kind()).collect();
                if items.len() != names.len() {
                    "the member's array has another number of items"
                } else if (items.iter().zip(names))
                    .any(|(item, name)| *item == JsonKind::Null && name.is_some())
                {
                    "it names an item that is null, which is not sent"
                } else {
                    continue;
                }
            }
        };
        return Err(name.refused(member, why));
    }
    Ok(())
}

/// The JSON text of a URL-encoded text member whose line breaks are CR LF (OA31-081), or `None`
/// when it holds none in its string or in an array item that is a string. Only for a value that
/// [`canonical_field`] has taken.
fn broken_lines(value: JsonRef<'_>, limits: &Limits) -> Option<String> {
    let line = |value: JsonRef<'_>| {
        let text = (value.as_str()).filter(|text| text.contains(['\r', '\n']))?;
        serde_json_compat::to_string(&line_breaks(text)).ok()
    };
    let Some(items) = value.elements() else {
        return line(value);
    };
    let (mut found, mut array) = (false, String::from("["));
    for (index, item) in items.enumerate() {
        if index > 0 {
            array.push(',');
        }
        let chars = limits.number_conversion_chars;
        match line(item) {
            Some(text) => {
                found = true;
                array.push_str(&text);
            }
            // Never `None`: `canonical_field` has written the whole array under the same limits.
            None => array.push_str(&compact(item, chars, limits.depth, usize::MAX).ok()?),
        }
    }
    array.push(']');
    found.then_some(array)
}

/// Each line break in `text`, a CR LF, CR or LF, as CR LF, as RFC 1866 has it for a form
/// (OA31-081).
pub(crate) fn line_breaks(text: Cow<'_, str>) -> Cow<'_, str> {
    if !text.contains(['\r', '\n']) {
        return text;
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    Cow::Owned(text.replace('\n', "\r\n"))
}

/// Prepare logical fields for shapes and codings the client serializes itself.
pub(crate) fn logical_fields(
    body: JsonRef<'_>,
    form: Form<'_>,
    limits: &Limits,
    multipart: bool,
    per_item: bool,
    formats: Option<JsonRef<'_>>,
) -> Result<Option<Vec<(String, Value)>>, Unsendable> {
    let properties = form.schema.and_then(|s| s.get("properties"));
    let declares_transfer = multipart
        && form
            .encoding
            .and_then(Value::members)
            .is_some_and(|mut entries| entries.any(|(_, e)| transfer_header(&e) == Some(true)));
    let use_client = per_item
        || declares_transfer
        || formats.and_then(|f| f.get("body")).is_some()
        || (multipart
            && body.members().into_iter().flatten().any(|m| {
                m.name.as_str().is_some_and(|name| {
                    let property = properties.as_ref().and_then(|p| p.get(&name));
                    transfer(
                        property.as_ref(),
                        form.openapi30,
                        m.value.kind() == JsonKind::Array,
                    )
                    .is_some()
                })
            }));
    if !use_client {
        return Ok(None);
    }
    let mut fields = Vec::new();
    for (name, value, plan) in plan(body, form, multipart)? {
        if multipart && !part_name(&name) {
            return Err(Unsendable::member(&name, part_name_problem(&name)));
        }
        let mut exact =
            canonical_field(value, limits).map_err(|why| Unsendable::member(&name, why))?;
        // The client writes a line break as given, which is right under 3.2 alone (OA32-018).
        if !multipart
            && !form.openapi32
            && matches!(
                plan,
                Plan::Media {
                    kind: Kind::Text | Kind::ByValue,
                    ..
                }
            )
            && let Some(text) = broken_lines(value, limits)
        {
            exact = crate::request::client_value(&text, limits)
                .map_err(|why| Unsendable::member(&name, why))?;
        }
        fields.push((name.into_owned(), exact));
    }
    Ok(Some(fields))
}

/// Whether an Encoding Object declares a `Content-Transfer-Encoding` part header, whatever
/// its declaration; `None` when its `headers` is not an object, which rules none out.
fn transfer_header(entry: &Value) -> Option<bool> {
    let Some(headers) = entry.get("headers") else {
        return Some(false);
    };
    Some(
        headers
            .members()?
            .any(|(key, _)| key.eq_ignore_ascii_case("content-transfer-encoding")),
    )
}

/// Whether a `Content-Transfer-Encoding` Header Object may require one coding (OA31-084): by
/// a `const` or a sole `enum` value, or in a schema that this does not follow.
pub(crate) fn may_settle_coding(header: &Value) -> bool {
    let Some(schema) = header.get("schema") else {
        return header.get("content").is_some();
    };
    ["const", "$ref", "$dynamicRef", "allOf", "anyOf", "oneOf"]
        .iter()
        .any(|key| schema.get(key).is_some())
        || (schema.get("enum")).is_some_and(|values| values.elements().is_none_or(|e| e.len() < 2))
}

pub(crate) fn identity_coding(coding: &Value) -> bool {
    coding.as_str().is_some_and(|name| {
        ["7bit", "8bit", "binary"]
            .iter()
            .any(|id| name.eq_ignore_ascii_case(id))
    })
}

fn identity_part(schema: Option<&Value>) -> bool {
    schema
        .and_then(|s| s.get("contentEncoding"))
        .as_ref()
        .is_some_and(identity_coding)
}

/// What a kind rule says of a form body no body is offered under: the rule, what a report
/// says, naming the member or Encoding Object at fault, and whether the rule makes the
/// request body unusable, so that a required body leaves its target unusable, rather than
/// only a member's field or part unsendable.
pub(crate) struct Defect {
    pub rule: &'static str,
    pub sentence: Message,
    pub body_unusable: bool,
    pub remedy: crate::Remedy,
}

/// A multipart declaration for which pull cannot supply a concrete choice.
pub(crate) fn range_only_part(form: Form<'_>, multipart: bool) -> Option<Defect> {
    // No position of a list is required.
    if form.takes_list(multipart) {
        return None;
    }
    let rules = form.rules(multipart);
    let (name, _) = form
        .encoding
        .and_then(Value::members)?
        .filter(|(name, entry)| lacks_choice(form, name, entry, rules))
        .min_by_key(|(name, _)| !requires_member(form.schema, name))?;
    let optional;
    let name = if requires_member(form.schema, name) {
        name
    } else {
        // The same check that blocked the offer must identify the media choice
        // as the cause. Another member may have stopped the projection first.
        let Err(ProjectionProblem::MissingPartMedia(member)) = projection(form, multipart) else {
            return None;
        };
        optional = member;
        &optional
    };
    let (sentence, remedy) = part_media_required(name);
    Some(Defect {
        rule: "OA31-078",
        sentence,
        body_unusable: true,
        remedy,
    })
}

/// Whether a call with a value for this member is refused until the binding chooses its type.
fn lacks_choice(form: Form<'_>, name: &str, entry: &Value, rules: Rules) -> bool {
    part_choice(form.part_media, name).is_none_or(|choice| choice.media().is_none())
        && range_only_encoding(name, entry, rules)
}

fn range_only_encoding(name: &str, entry: &Value, rules: Rules) -> bool {
    !rules.styled(Some(entry))
        && entry.get("contentType").is_some_and(|declared| {
            declared.as_str().is_some_and(|declared| {
                let types = media::list(declared);
                choice_required(&types, rules.multipart)
                    && types.iter().all(|text| Media::parse(text).is_some())
                    && first_part_media(name, Some(entry), rules).is_none()
            })
        })
}

/// Whether a valid authored choice fills a part's range-only declaration.
pub(crate) fn chooses_range_part(form: Form<'_>, parts: JsonRef<'_>, multipart: bool) -> bool {
    let rules = form.rules(multipart);
    if form.takes_list(multipart) {
        return form.entries().iter().any(|(key, entry)| {
            part_choice(Some(parts), key).is_some_and(|choice| choice.media().is_some())
                && range_only_encoding(key, entry, rules)
        });
    }
    form.encoding
        .and_then(Value::members)
        .is_some_and(|mut entries| {
            entries.any(|(name, entry)| {
                part_choice(Some(parts), name).is_some_and(|choice| choice.media().is_some())
                    && range_only_encoding(name, &entry, rules)
            })
        })
}

/// What a member whose contentType names no one type needs, and the binding data that says it.
pub(crate) fn part_media_required(name: &str) -> (Message, crate::Remedy) {
    let message = message!(
        "The form member {:?} cannot be sent: {}.",
        name,
        Message::from(PART_MEDIA_REQUIRED.message)
    );
    (message, part_media_remedy(PART_MEDIA, name))
}

fn part_media_remedy(place: &str, name: &str) -> crate::Remedy {
    let at = format!("/{place}/{}", crate::request::pointer_token(name));
    crate::Remedy::binding_data(at).stated()
}

/// The first defect a kind rule decides in a form body under its Media Type Object `form`,
/// `multipart` for `multipart/form-data`: an Encoding Object's `contentType` that is not a
/// media type or holds CR or LF, which makes the request body unusable, or that is a list or
/// a range, so that the member it names cannot be sent without a choice (OA31-078); and in
/// multipart a member whose property schema, or for an array its `items`, declares a
/// excluded content coding, whose part cannot be sent (OA31-084; OA30-019 under the 3.0 kind). A
/// member's defect makes the body unusable only when the body schema requires the member.
/// What is read through a reference is not judged here. `None` when no such defect is found.
pub(crate) fn defect(form: Form<'_>, multipart: bool) -> Option<Defect> {
    if form.takes_list(multipart) {
        let problem = lists::check_entries(form).err()?;
        return Some(Defect {
            rule: "OA31-023",
            sentence: message!("The multipart body cannot be sent: {}.", problem.message),
            body_unusable: true,
            remedy: *problem.remedy?,
        });
    }
    if let Some((sentence, remedy)) = malformed_content_type(form, multipart) {
        return Some(Defect {
            rule: "OA31-078",
            sentence,
            body_unusable: true,
            remedy,
        });
    }
    if multipart
        && !form.openapi30
        && let Err(ProjectionProblem::MisplacedDialect(at)) = projection(form, true)
    {
        return Some(Defect {
            rule: "OA31-079",
            sentence: crate::form_schema::dialect_message(&at.location().pointer),
            body_unusable: true,
            remedy: crate::Remedy::description(at.location().pointer),
        });
    }
    if let Some(defect) = range_only_part(form, multipart) {
        return Some(defect);
    }
    let rules = form.rules(multipart);
    if let Err(problem) = check_encodings(form.encoding, rules)
        && problem.class == Some(RefusalClass::Unusable)
        && let Some(remedy) = problem.remedy
    {
        return Some(Defect {
            rule: "OA31-023",
            sentence: problem.message,
            body_unusable: true,
            remedy: *remedy,
        });
    }
    None
}

/// Report the first encoding declaration that prevents writing the body.
fn check_encodings(encoding: Option<&Value>, rules: Rules) -> Result<(), ValueProblem> {
    let Some(encoding) = encoding else {
        return Ok(());
    };
    let entries = encoding.members().ok_or_else(|| {
        ValueProblem::from(FormProblem::new(
            RefusalClass::Unusable,
            "the encoding map is not an object (OA31-023)",
        ))
        .with_remedy(crate::Remedy::description(encoding.location().pointer))
    })?;
    for (_, entry) in entries {
        check_entry(&entry, rules)?;
    }
    Ok(())
}

/// Why one Encoding Object prevents writing the body.
fn check_entry(entry: &Value, rules: Rules) -> Result<(), ValueProblem> {
    if entry.kind() != ValueKind::Object {
        return Err(ValueProblem::from(MALFORMED_ENCODING)
            .with_remedy(crate::Remedy::description(entry.location().pointer)));
    }
    if rules.styled(Some(entry)) {
        use dynamic_openapi_client::inspect::Edition;
        let edition = if rules.openapi32 {
            Edition::OpenApi32
        } else {
            Edition::OpenApi31
        };
        if let Err(problem) =
            dynamic_openapi_client::form::check_encoding_style(entry, edition, rules.multipart)
        {
            for (name, label) in [
                ("explode", "its Encoding Object's explode"),
                ("allowReserved", "its Encoding Object's allowReserved"),
            ] {
                if let Some(flag) = entry.get(name)
                    && flag.as_bool().is_none()
                {
                    return Err(boolean_field(label, &flag));
                }
            }
            let target = entry
                .get("style")
                .map(|v| v.location().pointer)
                .or_else(|| problem.location().map(|location| location.pointer.clone()))
                .unwrap_or_else(|| entry.location().pointer);
            let why = if entry.get("style").is_some_and(|v| v.as_str().is_none()) {
                "its Encoding Object's style must be a string (OA31-023)"
            } else {
                "its Encoding Object names a style not defined for a query parameter (OA31-023)"
            };
            return Err(
                ValueProblem::from(FormProblem::new(RefusalClass::Unusable, why))
                    .with_remedy(crate::Remedy::description(target)),
            );
        }
    }
    if !rules.styled(Some(entry))
        && let Some(declared) = entry.get("contentType")
        && !valid_content_type(&declared)
    {
        return Err(ValueProblem::from(MALFORMED_CONTENT_TYPE)
            .with_remedy(crate::Remedy::description(declared.location().pointer)));
    }
    if rules.multipart
        && let Some(headers) = entry.get("headers")
        && headers.members().is_none()
    {
        return Err(ValueProblem::from(MALFORMED_HEADERS)
            .with_remedy(crate::Remedy::description(headers.location().pointer)));
    }
    Ok(())
}

fn boolean_field(field: &'static str, value: &Value) -> ValueProblem {
    ValueProblem {
        class: Some(RefusalClass::Unusable),
        message: message!(
            "{} is {}, but must be a boolean (OA31-023)",
            Message::from(field),
            crate::analysis::non_boolean(value)
        ),
        limit: None,
        remedy: Some(Box::new(crate::Remedy::description(
            value.location().pointer,
        ))),
    }
}

/// A media-branch value's field or part: under `declared`, the member's `contentType` as
/// written with its kind, or else OAS's default for `kind`. Its octets are at most
/// `remaining`. `breaks` makes a line break in text CR LF, as
/// `application/x-www-form-urlencoded` sends it.
fn piece(
    value: JsonRef<'_>,
    kind: Kind,
    declared: Option<&(String, Kind)>,
    limits: &Limits,
    remaining: usize,
    urlencoded: bool,
) -> Result<Piece, ValueProblem> {
    let kind = match kind {
        Kind::ByValue => match value.kind() {
            JsonKind::Object | JsonKind::Array => Kind::Json,
            _ => Kind::Text,
        },
        kind => kind,
    };
    let media = match declared {
        Some((text, _)) => text.clone(),
        None => match kind {
            Kind::Json => "application/json",
            Kind::Octets => "application/octet-stream",
            _ => "text/plain",
        }
        .to_owned(),
    };
    let octets = member_octets(value, kind, limits, remaining, urlencoded)?;
    if octets.len() > remaining {
        return Err(past("limits.body_bytes", limits.body_bytes));
    }
    Ok(Piece {
        media,
        octets,
        kind,
    })
}

/// A property schema's one type name, or the one beside `"null"`; `None` for any other
/// type form or none.
pub(crate) fn property_type(property: Option<&Value>) -> Option<String> {
    let declared = property?.get("type")?;
    match declared.kind() {
        ValueKind::String => declared.as_str().map(str::to_owned),
        ValueKind::Array => {
            let names: Vec<String> = declared
                .elements()?
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            match names
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                [one] => Some((*one).to_owned()),
                [a, "null"] | ["null", a] => Some((*a).to_owned()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The kind an Encoding Object's `contentType` gives: one concrete media type, by the
/// content table's rows. A list, a range, or text that is not a media type cannot be sent; a
/// comma inside a quoted parameter value makes no list ([`crate::media::list`]).
fn content_type(declared: &str) -> Result<Kind, FormProblem> {
    if crate::media::list(declared).len() > 1 {
        return Err(CONTENT_TYPE_LIST);
    }
    let media = Media::parse(declared).ok_or(MALFORMED_CONTENT_TYPE)?;
    if media.range() {
        return Err(CONTENT_TYPE_LIST);
    }
    if !media.concrete() {
        return Err(CLIENT_MEDIA);
    }
    if media.kind() == "multipart" && !media.is("multipart", "form-data") {
        return Err(FormProblem::new(
            RefusalClass::Excluded,
            "its contentType is a multipart type other than multipart/form-data (OA31-073, OA31-132)",
        ));
    }
    match media.row() {
        media::Row::Json => Ok(Kind::Json),
        media::Row::Multipart | media::Row::Form => Err(NESTED_FORM),
        media::Row::Text => Ok(Kind::Text),
        media::Row::Other => Ok(Kind::Octets),
    }
}

/// A media-branch value's octets under a decided `kind`, at most `remaining` of them; in
/// a URL-encoded field, a line break in text, CR LF or a CR or LF alone, is made CR LF.
fn member_octets(
    value: JsonRef<'_>,
    kind: Kind,
    limits: &Limits,
    remaining: usize,
    urlencoded: bool,
) -> Result<Vec<u8>, ValueProblem> {
    let chars = limits.number_conversion_chars;
    match kind {
        Kind::Json => compact(value, chars, limits.depth, remaining)
            .map(String::into_bytes)
            .map_err(|stopped| match stopped {
                Unwritten::Depth => ValueProblem::limited(
                    "limits.depth",
                    message!(
                        "its JSON text is nested deeper than limits.depth, {}",
                        limits.depth
                    ),
                ),
                Unwritten::Length => past("limits.body_bytes", limits.body_bytes),
                Unwritten::Numeral => ValueProblem::limited(
                    "limits.number_conversion_chars",
                    message!(
                        "a number is longer than limits.number_conversion_chars, {}",
                        limits.number_conversion_chars
                    ),
                ),
                Unwritten::Undecoded => crate::request::SURROGATE.into(),
            }),
        Kind::Text => {
            let text = match value.kind() {
                JsonKind::Object | JsonKind::Array => {
                    return Err(
                        "a text part takes a string, a number or a boolean (OA31-073)".into(),
                    );
                }
                _ => crate::request::scalar_text(value, chars).ok_or_else(|| {
                    ValueProblem::limited(
                        "limits.number_conversion_chars",
                        message!(
                            "its number is longer than limits.number_conversion_chars, {}",
                            chars
                        ),
                    )
                })?,
            };
            let text = if urlencoded { line_breaks(text) } else { text };
            if text.len() > remaining {
                return Err(past("limits.body_bytes", limits.body_bytes));
            }
            Ok(text.into_owned().into_bytes())
        }
        Kind::Octets if urlencoded => {
            let text = value.as_str().filter(|_| value.kind() == JsonKind::String)
                .ok_or("a URL-encoded binary field takes a canonical Base64 string (OA31-085, OA30-020)")?;
            if text.len() > remaining {
                return Err(past("limits.body_bytes", limits.body_bytes));
            }
            crate::content::decoded(value, remaining, limits.body_bytes)
                .map_err(|_| "a URL-encoded binary field takes a canonical Base64 string (OA31-085, OA30-020)")?;
            Ok(text.into_owned().into_bytes())
        }
        Kind::Octets => crate::content::decoded(value, remaining, limits.body_bytes),
        Kind::ByValue => Err("this implementation does not decide how it is written".into()),
    }
}

/// Why compact JSON text was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unwritten {
    /// It nests arrays and objects deeper than the client's `Limits::depth`.
    Depth,
    /// Its text passes the byte budget.
    Length,
    /// A number's numeral is longer than the client's numeral limit.
    Numeral,
    /// A string or member name holds an unpaired surrogate.
    Undecoded,
}

/// Compact JSON text: no insignificant whitespace, object members in ascending order of
/// their names' UTF-16 code units, strings escaped as RFC 8785 escapes them, and numbers as
/// their canonical numerals. `Err` with why past `depth` nested arrays and objects (the
/// client's `Limits::depth`), past `limit` bytes of text, for a numeral past `number_chars`
/// or for a string holding an unpaired surrogate: nothing is built beyond any of them.
pub(crate) fn compact(
    value: JsonRef<'_>,
    number_chars: usize,
    depth: usize,
    limit: usize,
) -> Result<String, Unwritten> {
    let mut out = Compact {
        text: String::new(),
        limit,
        number_chars,
    };
    out.write(value, depth)?;
    Ok(out.text)
}
/// Compact JSON text written within a byte budget.
struct Compact {
    text: String,
    limit: usize,
    number_chars: usize,
}
impl Compact {
    fn push(&mut self, text: &str) -> Result<(), Unwritten> {
        if self
            .text
            .len()
            .checked_add(text.len())
            .is_none_or(|n| n > self.limit)
        {
            return Err(Unwritten::Length);
        }
        self.text.push_str(text);
        Ok(())
    }
    /// One value, with `depth` more levels of arrays and objects allowed inside it.
    fn write(&mut self, value: JsonRef<'_>, depth: usize) -> Result<(), Unwritten> {
        match value.kind() {
            JsonKind::Null | JsonKind::Boolean => self.push(&value.text()),
            JsonKind::Number => {
                let numeral = value
                    .as_number()
                    .and_then(|n| n.canonical_text(self.number_chars))
                    .ok_or(Unwritten::Numeral)?;
                self.push(&numeral)
            }
            JsonKind::String => {
                let escaped = value
                    .as_str()
                    .and_then(|s| serde_json_compat::to_string(&*s).ok())
                    .ok_or(Unwritten::Undecoded)?;
                self.push(&escaped)
            }
            JsonKind::Array => {
                let depth = depth.checked_sub(1).ok_or(Unwritten::Depth)?;
                self.push("[")?;
                for (i, item) in value.elements().into_iter().flatten().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    self.write(item, depth)?;
                }
                self.push("]")
            }
            JsonKind::Object => {
                let depth = depth.checked_sub(1).ok_or(Unwritten::Depth)?;
                let mut members: Vec<_> = value.members().into_iter().flatten().collect();
                members.sort_by(|a, b| {
                    let (a, b) = (a.name.as_str(), b.name.as_str());
                    a.unwrap_or_default()
                        .encode_utf16()
                        .cmp(b.unwrap_or_default().encode_utf16())
                });
                self.push("{")?;
                for (i, member) in members.iter().enumerate() {
                    if i > 0 {
                        self.push(",")?;
                    }
                    let name = member
                        .name
                        .as_str()
                        .and_then(|n| serde_json_compat::to_string(&*n).ok())
                        .ok_or(Unwritten::Undecoded)?;
                    self.push(&name)?;
                    self.push(":")?;
                    self.write(member.value, depth)?;
                }
                self.push("}")
            }
        }
    }
}

/// Visit the same logical pairs the client writes. The caller accounts for
/// form encoding or multipart framing before retaining any pair.
fn styled_pairs(
    name: &str,
    value: &Value,
    encoding: &Value,
    limits: &Limits,
    multipart: bool,
    mut emit: impl FnMut(PairEvent<'_>) -> Result<(), ValueProblem>,
) -> Result<(), ValueProblem> {
    use dynamic_openapi_client::diagnostics::{Code, DiagnosticReason};
    let style = encoding.get("style");
    let style = style.as_ref().and_then(Value::as_str).unwrap_or("form");
    let mut stopped = None;
    dynamic_openapi_client::visit_form_pairs(
        name,
        value,
        encoding,
        multipart,
        None,
        limits.form_metadata_bytes,
        |event| {
            #[cfg(test)]
            if let PairEvent::Text(piece, _) = &event {
                BUILT.with(|b| b.set(b.get() + piece.len()));
            }
            emit(event).map_err(|problem| {
                stopped = Some(problem);
                crate::Diagnostic::new(Code::Cancelled)
            })
        },
    )
    .map_err(|error| {
        stopped.unwrap_or_else(|| {
            let at = error
                .location()
                .map(|l| l.pointer.as_str())
                .unwrap_or_default();
            match error.reason() {
                Some(DiagnosticReason::AmbiguousStyleDelimiter)
                    if style == "deepObject" && name.contains(['[', ']']) =>
                {
                    Message::from("its data holds a delimiter of deepObject (OA31-067)").into()
                }
                Some(DiagnosticReason::AmbiguousStyleDelimiter) => message!(
                    "its data holds a delimiter of {} (OA31-067)",
                    Message::word(style)
                )
                .into(),
                Some(
                    DiagnosticReason::UnsupportedStyleValue
                    | DiagnosticReason::ArrayFormatRequired { .. },
                ) => message!("its value at {:?} cannot be written in {} style with the chosen array format (OA31-059)", if at.is_empty() { "/" } else { at }, Message::word(style))
                    .into(),
                Some(DiagnosticReason::Limit { .. }) => ValueProblem::json_limit(&error, limits),
                _ => FormProblem::new(
                    RefusalClass::Unusable,
                    "its Encoding Object does not declare a usable query style (OA31-023)",
                )
                .into(),
            }
        })
    })
}

/// The fields a style-branch member contributes to `application/x-www-form-urlencoded`
/// content: each pair it emits, its name and value encoded as in a query (OA31-081), a
/// `deepObject` name's brackets and a joined value's space or `|` delimiter
/// percent-encoded, and under `allowReserved` a value's reserved characters and valid
/// triples passed as OA31-066 says. Each piece is written, and charged, as it is produced.
fn styled_fields(
    name: &str,
    value: JsonRef<'_>,
    encoding: &Value,
    limits: &Limits,
    out: &mut Urlencoded<'_>,
) -> Result<(), ValueProblem> {
    let exact = canonical_field(value, limits)?;
    let reserved = encoding.get("allowReserved").and_then(|v| v.as_bool()) == Some(true);
    let mut write = |event: PairEvent<'_>| {
        match event {
            PairEvent::Start(name, key) => {
                out.field()?;
                out.component(
                    name.as_bytes(),
                    UrlEncoding::Query {
                        allow_reserved: false,
                    },
                )?;
                if let Some(key) = key {
                    out.raw("%5B")?;
                    out.component(
                        key.as_bytes(),
                        UrlEncoding::Query {
                            allow_reserved: false,
                        },
                    )?;
                    out.raw("%5D")?;
                }
                out.raw("=")?;
            }
            PairEvent::Text(piece, value) => {
                out.component(
                    piece.as_bytes(),
                    UrlEncoding::Query {
                        allow_reserved: reserved && value,
                    },
                )?;
            }
            PairEvent::Delimiter(",") => out.raw(",")?,
            PairEvent::Delimiter(delimiter) => out.component(
                delimiter.as_bytes(),
                UrlEncoding::Query {
                    allow_reserved: false,
                },
            )?,
            PairEvent::End => {}
        }
        Some(())
    };
    styled_pairs(name, &exact, encoding, limits, false, |event| {
        write(event).ok_or_else(|| form_work_limit(limits))
    })
}

#[cfg(test)]
thread_local! {
    /// The octets of the pieces a style-branch member's serialization has produced.
    static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multipart(
        body: JsonRef<'_>,
        form: Form<'_>,
        limits: &Limits,
    ) -> Result<Vec<Field>, Unsendable> {
        super::multipart(body, form, limits).map(|(fields, _)| fields)
    }
    use openbindings::JsonValue;

    #[test]
    fn private_form_converters_identify_the_invalid_media_and_kind() {
        let invalid_part = Piece {
            media: "invalid".into(),
            octets: Vec::new(),
            kind: Kind::Text,
        };
        let problem = check_text(&invalid_part, "photo", false).unwrap_err();
        assert_eq!(problem.reason.class, Some(RefusalClass::Unusable));
        assert_eq!(&*problem.reason.message, "its media type does not parse");

        let limits = Limits::default();
        let value = JsonValue::parse("null").unwrap();
        let problem = member_octets(
            value.view(),
            Kind::ByValue,
            &limits,
            limits.body_bytes,
            false,
        )
        .unwrap_err();
        assert_eq!(
            &*problem.message,
            "this implementation does not decide how it is written"
        );
        let Err(problem) =
            crate::content::content("invalid", value.view(), form(None, None), &limits)
        else {
            panic!("expected failure for an invalid media type");
        };
        assert_eq!(problem.reason.class, Some(RefusalClass::NotSupported));
        assert_eq!(
            &*problem.reason.message,
            "this implementation does not read its media type"
        );
    }

    #[test]
    fn a_raw_part_type_and_style_keep_their_own_causes() {
        let limits = Limits::default();
        let raw_schema = Value::parse(
            r#"{"type":"object","properties":{"part":{"type":"unexpected"}}}"#,
            limits.clone(),
        )
        .unwrap();
        let (message, remedy) = unprojected(form(Some(&raw_schema), None), true).unwrap();
        assert!(message.contains(PART_TYPE.message), "{message}");
        assert!(remedy.is_some());

        let schema = Value::parse(
            r#"{"type":"object","properties":{"part":{"type":"array","items":{"type":"string"}}}}"#,
            limits.clone(),
        )
        .unwrap();
        let encoding = Value::parse(
            r#"{"part":{"style":"pipeDelimited","explode":true}}"#,
            limits,
        )
        .unwrap();
        assert!(unprojected(form(Some(&schema), Some(&encoding)), true).is_none());
    }

    #[test]
    fn converting_a_part_preserves_the_json_budget_that_stopped_it() {
        let limits = Limits {
            depth: 1,
            ..Limits::default()
        };
        let cause = Value::parse("[[null]]", limits.clone()).unwrap_err();
        let problem = ValueProblem::json_limit(&cause, &limits);
        assert_eq!(problem.limit, Some("limits.depth"));
        assert_eq!(problem.class, Some(RefusalClass::NotSupported));
        assert!(problem.message.contains("maximum 1"));
    }

    #[test]
    fn the_form_writer_reports_the_first_cause_that_stops_serialization() {
        use crate::RefusalClass::{CannotBeSent, Excluded, NotSupported};
        let limits = Limits::default();
        for (encoding, input, class, cause) in [
            (
                r#"{"style":"pipeDelimited"}"#,
                r#"["bad|item", []]"#,
                CannotBeSent,
                "its data holds a delimiter of pipeDelimited (OA31-067)",
            ),
            (
                r#"{"style":"pipeDelimited"}"#,
                r#"[[], "bad|item"]"#,
                CannotBeSent,
                "with the chosen array format (OA31-059)",
            ),
            (
                r#"{"style":"form","explode":true}"#,
                r#"{"bad\"":"ok"}"#,
                CannotBeSent,
                "name",
            ),
            (
                r#"{"contentType":"text/*"}"#,
                r#""ok""#,
                CannotBeSent,
                "list or range",
            ),
            (
                r#"{"contentType":"multipart/mixed"}"#,
                r#""ok""#,
                Excluded,
                "(OA31-073, OA31-132)",
            ),
            (
                r#"{"contentType":"multipart/example+json"}"#,
                r#""ok""#,
                Excluded,
                "(OA31-073, OA31-132)",
            ),
            (
                r#"{"contentType":"multipart/form-data"}"#,
                r#""ok""#,
                NotSupported,
                "the writer does not support nested form content",
            ),
            (
                r#"{"contentType":"application/x-www-form-urlencoded"}"#,
                r#""ok""#,
                NotSupported,
                "the writer does not support nested form content",
            ),
        ] {
            let encoding = Value::parse(format!(r#"{{"v":{encoding}}}"#), limits.clone()).unwrap();
            let input = JsonValue::parse(format!(r#"{{"v":{input}}}"#)).unwrap();
            for multi in [false, true] {
                if !multi && cause == "name" {
                    continue;
                }
                let form = form(None, Some(&encoding));
                let error = if multi {
                    multipart(input.view(), form, &limits).err()
                } else {
                    urlencoded(input.view(), form, &limits).err()
                }
                .expect("form refusal");
                assert_eq!(error.reason.class, Some(class), "{error:?}");
                assert!(error.reason.message.contains(cause), "{error:?}");
            }
        }
    }

    #[test]
    fn an_unsupported_nested_form_calls_for_a_writer_that_can_send_it() {
        let limits = Limits::default();
        let input = JsonValue::parse(r#"{"v":"ok"}"#).unwrap();
        for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
            let encoding = Value::parse(
                format!(r#"{{"v":{{"contentType":"{media}"}}}}"#),
                limits.clone(),
            )
            .unwrap();
            for error in [
                multipart(input.view(), form(None, Some(&encoding)), &limits).err(),
                urlencoded(input.view(), form(None, Some(&encoding)), &limits).err(),
            ] {
                let reason = error.expect("form refusal").reason;
                let remedy = reason.remedy.expect("writer limitation");
                assert_eq!(remedy.kind(), "implementation");
                assert_eq!(remedy.target(), "nested form content");
            }
        }
    }

    #[test]
    fn deep_object_delimiter_remedy_applies_to_data_keys() {
        let limits = Limits::default();
        for (name, key, reason) in [
            (
                "f[x]",
                "a",
                "its data holds a delimiter of deepObject (OA31-067)",
            ),
            (
                "f",
                "a[x]",
                "its data holds a delimiter of deepObject (OA31-067)",
            ),
        ] {
            let encoding = Value::parse(
                format!(r#"{{"{name}":{{"style":"deepObject","explode":true}}}}"#),
                limits.clone(),
            )
            .unwrap();
            let input = JsonValue::parse(format!(r#"{{"{name}":{{"{key}":"1"}}}}"#)).unwrap();
            let why = urlencoded(input.view(), form(None, Some(&encoding)), &limits).unwrap_err();
            assert_eq!(&*why.reason.message, reason);
        }
    }

    #[test]
    fn encoding_refusals_identify_the_declaration() {
        let limits = Limits::default();
        let input = JsonValue::parse(r#"{"v":"ok"}"#).unwrap();
        for (encoding, cause) in [
            ("[]", "the encoding map is not an object (OA31-023)"),
            (
                r#"{"v":5}"#,
                "an Encoding Object is not an object (OA31-023)",
            ),
            (
                r#"{"v":{"contentType":5}}"#,
                "a malformed contentType (OA31-078)",
            ),
            (
                r#"{"v":{"contentType":"text/"}}"#,
                "a malformed contentType (OA31-078)",
            ),
            (
                r#"{"v":{"explode":"yes"}}"#,
                r#"its Encoding Object's explode is the string "yes", but must be a boolean (OA31-023)"#,
            ),
            (
                r#"{"v":{"allowReserved":1}}"#,
                "its Encoding Object's allowReserved is 1, but must be a boolean (OA31-023)",
            ),
            (
                r#"{"v":{"headers":[]}}"#,
                "headers field is not an object (OA31-023)",
            ),
        ] {
            let encoding = Value::parse(encoding, limits.clone()).unwrap();
            let why = multipart(input.view(), form(None, Some(&encoding)), &limits)
                .err()
                .expect("expected encoding refusal");
            assert_eq!(why.reason.class, Some(RefusalClass::Unusable), "{why:?}");
            assert!(why.reason.message.contains(cause), "{why:?}");
        }
    }

    #[test]
    fn projection_cites_the_part_name_rule_in_both_encoding_branches() {
        let limits = Limits::default();
        let schema = Value::parse(
            r#"{"type":"object","properties":{"é":{"type":"string"}}}"#,
            limits.clone(),
        )
        .unwrap();
        let styled = Value::parse(r#"{"é":{"style":"form"}}"#, limits).unwrap();
        for encoding in [None, Some(&styled)] {
            let (message, remedy) = unprojected(form(Some(&schema), encoding), true).unwrap();
            assert!(message.ends_with("(OA31-082)."), "{message}");
            assert!(remedy.is_none());
        }
    }

    #[test]
    fn an_overflowing_form_work_count_names_its_bound() {
        let why = Unsendable::body(form_work_limit(&Limits::default()));
        assert_eq!(why.reason.limit, Some("limits.form_work"));
        assert_eq!(Some(crate::RefusalClass::NotSupported), why.reason.class);
    }

    #[test]
    fn a_joined_style_value_is_charged_as_each_piece_is_built() {
        // `1e255` is five octets of input and a 256-character numeral. A joined value of
        // 2,000 of them would build 512,000 octets of pieces; within a 4 KiB body budget,
        // each piece is charged as it is produced, so at most one piece past the budget is
        // ever built, in either form media type and for an array or an object.
        const LIMIT: usize = 4096;
        let numeral = 256;
        let array = format!("[{}]", vec!["1e255"; 2000].join(","));
        let object = format!(
            "{{{}}}",
            (0..2000)
                .map(|i| format!(r#""k{i:04}":1e255"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let limits = Limits {
            body_bytes: LIMIT,
            ..Limits::default()
        };
        for value in [array, object] {
            let body = JsonValue::parse(format!(r#"{{"v":{value}}}"#)).unwrap();
            for style in ["form", "spaceDelimited", "pipeDelimited"] {
                let encoding = Value::parse(
                    format!(r#"{{"v":{{"style":"{style}","explode":false}}}}"#),
                    Limits::default(),
                )
                .unwrap();
                for multipart in [false, true] {
                    BUILT.with(|b| b.set(0));
                    let written = if multipart {
                        super::multipart(body.view(), form(None, Some(&encoding)), &limits).is_ok()
                    } else {
                        urlencoded(body.view(), form(None, Some(&encoding)), &limits).is_ok()
                    };
                    assert!(!written, "{style} {multipart}");
                    let built = BUILT.with(std::cell::Cell::get);
                    assert!(
                        built <= LIMIT + 2 * numeral,
                        "{style} {multipart}: {built} octets built"
                    );
                }
            }
        }
    }

    fn form<'a>(schema: Option<&'a Value>, encoding: Option<&'a Value>) -> Form<'a> {
        Form {
            schema,
            unreadable: None,
            schema_issue: None,
            encoding,
            openapi30: false,
            ..Form::default()
        }
    }

    #[test]
    fn multipart_default_applies_to_text_parts_without_an_explicit_charset() {
        // OA31-074. The corpus exercises the style branch. The text row of the media
        // branch also takes the form default when the part's own charset is absent.
        let limits = Limits::default();
        let body = JsonValue::parse(r#"{"_charset_":"Us-AsCiI","note":"café"}"#).unwrap();
        let schema = Value::parse(
            r#"{"type":"object","properties":{"_charset_":{"type":"string"},"note":{"type":"string"}}}"#,
            limits.clone(),
        ).unwrap();
        let error = multipart(body.view(), form(Some(&schema), None), &limits)
            .err()
            .unwrap();
        assert!(
            matches!(&error.subject, crate::content::BodySubject::Member(name) if name == "note")
        );
        assert_eq!(error.reason.class, Some(crate::RefusalClass::CannotBeSent));
        assert!(error.reason.message.contains("_charset_"));
        assert!(urlencoded(body.view(), form(Some(&schema), None), &limits).is_ok());
    }

    #[test]
    fn form_content_is_bounded_before_it_is_built() {
        // A 1 KiB name repeated by 64 items needs 64 KiB of fields; with a 4 KiB body budget
        // the content refuses at the budget, and nothing past it is written.
        let body = JsonValue::parse(format!(
            r#"{{"{}":[{}]}}"#,
            "n".repeat(1024),
            vec!["0"; 64].join(",")
        ))
        .unwrap();
        let limits = |body_bytes: usize, form_parts: usize| Limits {
            body_bytes,
            form_parts,
            ..Limits::default()
        };
        assert!(urlencoded(body.view(), form(None, None), &limits(4096, 1024)).is_err());
        // The same budget for each limit: 64 fields of 1,026 bytes, with the 63 `&`.
        let fits = 64 * 1026 + 63;
        let text = urlencoded(body.view(), form(None, None), &limits(fits, 64)).unwrap();
        assert_eq!(text.len(), fits);
        assert!(urlencoded(body.view(), form(None, None), &limits(fits - 1, 64)).is_err());
        assert!(urlencoded(body.view(), form(None, None), &limits(fits, 63)).is_err());
        // Each exploded style-branch pair counts too.
        let encoding = Value::parse(
            format!(r#"{{"{}":{{"style":"form"}}}}"#, "n".repeat(1024)),
            Limits::default(),
        )
        .unwrap();
        assert!(
            urlencoded(
                body.view(),
                form(None, Some(&encoding)),
                &limits(4096, 1024)
            )
            .is_err()
        );
        assert!(urlencoded(body.view(), form(None, Some(&encoding)), &limits(fits, 64)).is_ok());
        // Multipart parts are charged alike, with the name and media type each copies: 64
        // parts of 1,024 + 10 bytes of metadata.
        let metadata = |form_parts, form_metadata_bytes| Limits {
            form_parts,
            form_metadata_bytes,
            ..Limits::default()
        };
        let copied = 64 * (1024 + "text/plain".len());
        let parts = |fields: Vec<Field>| match &fields[0].content {
            FieldContent::Parts { parts, .. } => parts.len(),
            FieldContent::Styled(_) | FieldContent::FramedStyle(_) => 0,
        };
        let schema = Value::parse(
            format!(
                r#"{{"type":"object","properties":{{"{}":{{"type":"array","items":{{"type":"integer"}}}}}}}}"#,
                "n".repeat(1024)
            ),
            Limits::default(),
        )
        .unwrap();
        let schema = Some(&schema);
        assert_eq!(
            parts(multipart(body.view(), form(schema, None), &metadata(64, copied)).unwrap()),
            64
        );
        assert!(multipart(body.view(), form(schema, None), &metadata(63, copied)).is_err());
        assert!(multipart(body.view(), form(schema, None), &metadata(64, copied - 1)).is_err());
        // A style-branch member's parts are charged alike, each with the name it carries.
        let styled = 64 * 1024;
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(64, styled)
            )
            .is_ok_and(|fields| matches!(fields[0].content, FieldContent::Styled(_)))
        );
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(63, styled)
            )
            .is_err()
        );
        assert!(
            multipart(
                body.view(),
                form(None, Some(&encoding)),
                &metadata(64, styled - 1)
            )
            .is_err()
        );
    }

    /// Whether the client prepares `fields` for the `multipart/form-data` body of
    /// `document`'s one target under `limits`.
    fn prepared(document: &str, fields: &[Field], limits: Limits) -> bool {
        let document = dynamic_openapi_client::Document::parse(document, None, limits).unwrap();
        let operation = document
            .operation("/upload", dynamic_openapi_client::inspect::Method::Post)
            .unwrap();
        let parts = client_parts(fields);
        operation
            .request()
            .media("multipart/form-data")
            .form_fields(client_fields(fields, &parts))
            .prepare()
            .is_ok()
    }
    /// The least value of a limit at most `upper` under which `holds`, which holds for every
    /// greater value, or `None` when it does not hold at `upper`.
    fn least(upper: usize, holds: impl Fn(usize) -> bool) -> Option<usize> {
        if !holds(upper) {
            return None;
        }
        let (mut low, mut high) = (0, upper);
        while low < high {
            let middle = low + (high - low) / 2;
            if holds(middle) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        Some(low)
    }

    #[test]
    fn multipart_content_is_charged_as_the_client_charges_it() {
        // For each body, the least `body_bytes`, `form_work`, `form_metadata_bytes` and
        // `boundary_attempts` under which the adapter writes it are the least under which
        // the client frames it: the boundary lines and part headers, a binary part's
        // filename, the work of planning, scanning and writing every part, reading each
        // member's Encoding headers, and each boundary the parts hold.
        let long = "x".repeat(10_000);
        let boundary = |k: usize| format!("openapi-boundary-{k:016x}");
        let all: String = (0..16).map(boundary).collect::<Vec<_>>().join(" ");
        let string = serde_json_compat::json!({"type": "string"});
        let strings = serde_json_compat::json!({"type": "array", "items": {"type": "string"}});
        let style = |style: &str, explode: bool| serde_json_compat::json!({"style": style, "explode": explode});
        let cases = [
            (
                "3.1.2",
                serde_json_compat::json!({"a": string, "": string}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({"a": "hello", "": "x"}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({"f": {}, "o": {"type": "object"}}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({"f": "AAEC", "o": {"k": 1, "j": [true]}}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({"tags": strings, "t": string}),
                serde_json_compat::json!({
                    "tags": {"headers": {"X-A": {}, "Content-Type": {}, "X-B": {"required": false}}},
                    "t": {"headers": {"content-type": {}}}
                }),
                serde_json_compat::json!({"tags": ["x", "", long], "t": long}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({"s": strings, "j": strings, "n": {"type": "array"}}),
                serde_json_compat::json!({
                    "s": style("form", true),
                    "j": style("form", false),
                    "n": {"style": "form", "headers": {"X-A": {}}}
                }),
                serde_json_compat::json!({"s": ["a", "", long], "j": ["a", long], "n": [1, 2.50, true]}),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({}),
                serde_json_compat::json!({
                    "sp": style("spaceDelimited", false),
                    "pi": style("pipeDelimited", false),
                    "d": style("deepObject", true),
                    "o": style("form", true),
                    "c": style("form", false)
                }),
                serde_json_compat::json!({
                    "sp": {"k": "v", "x": long},
                    "pi": ["a", long, "b"],
                    "d": {"a": "1", "b": long},
                    "o": {"m": "1", "n": "2"},
                    "c": {"m": "1", "n": "2"}
                }),
            ),
            (
                "3.0.4",
                serde_json_compat::json!({"a": string, "f": {"type": "string", "format": "binary"}}),
                serde_json_compat::json!({"a": {"headers": {"X-A": {}, "X-B": {}}}}),
                serde_json_compat::json!({"a": long, "f": "AAEC"}),
            ),
            // Parts that hold the first boundaries, so the client tries the next.
            (
                "3.1.2",
                serde_json_compat::json!({"a": string, "f": {}}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({
                    "a": format!("{} and {}", boundary(0), boundary(2)),
                    "f": "b3BlbmFwaS1ib3VuZGFyeS0wMDAwMDAwMDAwMDAwMDAx"
                }),
            ),
            (
                "3.1.2",
                serde_json_compat::json!({}),
                serde_json_compat::json!({"s": style("form", true)}),
                serde_json_compat::json!({"s": [boundary(0), boundary(1)], "t": "x"}),
            ),
            // A name holds a boundary only where a part carries it.
            (
                "3.1.2",
                serde_json_compat::json!({}),
                serde_json_compat::json!({}),
                serde_json_compat::json!({boundary(0): "x", boundary(1): [null], "t": "y"}),
            ),
        ];
        for (version, properties, encoding, body) in cases {
            let media = serde_json_compat::json!({
                "schema": {"type": "object", "properties": properties},
                "encoding": encoding
            });
            let document = serde_json_compat::json!({
                "openapi": version,
                "info": {"title": "Upload", "version": "1"},
                "servers": [{"url": "https://api.example"}],
                "paths": {"/upload": {"post": {
                    "requestBody": {"content": {"multipart/form-data": media}},
                    "responses": {"204": {"description": "empty"}}
                }}}
            })
            .to_string();
            let schema = Value::parse(media["schema"].to_string(), Limits::default()).unwrap();
            let encoding = Value::parse(media["encoding"].to_string(), Limits::default()).unwrap();
            let form = Form {
                schema: Some(&schema),
                unreadable: None,
                schema_issue: None,
                encoding: Some(&encoding),
                openapi30: version.starts_with("3.0"),
                ..Form::default()
            };
            let body = JsonValue::parse(body.to_string()).unwrap();
            let fields = multipart(body.view(), form, &Limits::default()).unwrap();
            let defaults = Limits::default();
            let limits = |set: &dyn Fn(&mut Limits)| {
                let mut limits = Limits::default();
                set(&mut limits);
                limits
            };
            type Set = fn(&mut Limits, usize);
            let settings: [(&str, usize, Set); 4] = [
                ("body_bytes", defaults.body_bytes, |l, v| l.body_bytes = v),
                ("form_work", defaults.form_work, |l, v| l.form_work = v),
                (
                    "form_metadata_bytes",
                    defaults.form_metadata_bytes,
                    |l, v| l.form_metadata_bytes = v,
                ),
                ("boundary_attempts", defaults.boundary_attempts, |l, v| {
                    l.boundary_attempts = v
                }),
            ];
            for (name, upper, set) in settings {
                let adapter = least(upper, |value| {
                    multipart(body.view(), form, &limits(&|l| set(l, value))).is_ok()
                });
                let client = least(upper, |value| {
                    prepared(&document, &fields, limits(&|l| set(l, value)))
                });
                assert!(client.is_some(), "{version} {media} {name}");
                assert_eq!(adapter, client, "{version} {media} {name}");
            }
        }
        // Parts holding every boundary the client tries leave it none: both refuse.
        let schema = Value::parse(r#"{"type":"object"}"#, Limits::default()).unwrap();
        let body = JsonValue::parse(serde_json_compat::json!({"a": all}).to_string()).unwrap();
        let empty = Value::parse("{}", Limits::default()).unwrap();
        let form = Form {
            schema: Some(&schema),
            unreadable: None,
            schema_issue: None,
            encoding: Some(&empty),
            openapi30: false,
            ..Form::default()
        };
        assert!(multipart(body.view(), form, &Limits::default()).is_err());
    }

    #[test]
    fn null_items_send_no_part() {
        // Empty and null items send no part. An encoded string sends one part (OA31-084).
        let coded = Value::parse(
            r#"{"type":"object","properties":{"c":{"type":"array","items":{"contentEncoding":"base64"}}}}"#,
            Limits::default(),
        )
        .unwrap();
        let coded = Form {
            schema: Some(&coded),
            unreadable: None,
            schema_issue: None,
            encoding: None,
            openapi30: false,
            ..Form::default()
        };
        for (text, count) in [
            (r#"{"a":"x","c":[]}"#, 1),
            (r#"{"a":"x","c":[null]}"#, 1),
            (r#"{"a":"x","c":["AA=="]}"#, 2),
        ] {
            let body = JsonValue::parse(text).unwrap();
            let written = multipart(body.view(), coded, &Limits::default()).unwrap();
            assert_eq!(written.len(), count, "{text}");
        }
    }

    #[test]
    fn compact_json_is_bounded_in_depth_and_length() {
        let nested = |levels: usize| format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
        for (levels, depth, written) in [(200, 128, false), (128, 128, true), (129, 128, false)] {
            let value = JsonValue::parse(nested(levels)).unwrap();
            assert_eq!(
                compact(value.view(), 256, depth, usize::MAX).map(|_| ()),
                if written {
                    Ok(())
                } else {
                    Err(Unwritten::Depth)
                },
                "{levels} levels at depth {depth}"
            );
        }
        // A number's numeral can be far longer than its text; nothing past the limit is
        // written.
        let value = JsonValue::parse(format!("[{}]", vec!["1e200"; 100].join(","))).unwrap();
        let full = compact(value.view(), 256, 128, usize::MAX).unwrap();
        assert_eq!(full.len(), 2 + 100 * 201 + 99);
        assert_eq!(
            compact(value.view(), 256, 128, full.len()).as_deref(),
            Ok(full.as_str())
        );
        assert_eq!(
            compact(value.view(), 256, 128, full.len() - 1),
            Err(Unwritten::Length)
        );
        assert_eq!(
            compact(value.view(), 200, 128, usize::MAX),
            Err(Unwritten::Numeral)
        );
    }

    /// A limit leaves a coding unknown; the caller's cancellation ends the reading.
    #[test]
    fn a_limit_is_no_cancellation() {
        let text = br##"{"openapi":"3.2.0","info":{"title":"T","version":"1"},"components":{
            "schemas":{"S":{"patternProperties":{"^f":{"contentEncoding":"base64"}}}},
            "mediaTypes":{"M":{"encoding":{"f":{"contentType":"application/jsonl"}}}}}}"##;
        let document = Document::parse(text, None, Limits::default()).unwrap();
        let at = |pointer: &str| {
            let mut names = pointer.split('/');
            names.try_fold(document.root(), |value, name| value.get(name))
        };
        let schema = at("components/schemas/S").unwrap();
        let encoding = at("components/mediaTypes/M/encoding").unwrap();
        let cancellation = Default::default();
        let read = |work: usize, cancelled: bool| {
            let limits = Limits {
                schema_fact_work: work,
                ..Limits::default()
            };
            let cancel = openbindings_invocation::CancellationToken::new();
            if cancelled {
                cancel.cancel();
            }
            let reader = crate::form_schema::Reader {
                control: &cancel,
                ..lists::reader(&document, &limits, &cancellation)
            };
            codings(Some(&schema), Some(&encoding), &reader).map(|all| all["f"].says(false, true))
        };
        assert_eq!(read(500_000, false).unwrap(), Ok(true));
        assert_eq!(read(500, false).unwrap(), Err("limits.schema_fact_work"));
        assert_eq!(
            read(500, true).unwrap_err().kind(),
            crate::ErrorKind::Cancelled
        );
    }
}
