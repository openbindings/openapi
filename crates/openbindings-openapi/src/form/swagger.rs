//! A Swagger 2.0 form: the `formData` parameters of a target, the media type their content
//! goes as, and that content (OA20-029).
//!
//! The parameters are checked where every other parameter is ([`crate::request`]). Here each
//! supplied one becomes one field, or one per item under `multi`, in the effective parameter
//! order. URL-encoded content takes the URL Standard's serializer with line breaks as CR LF,
//! and a file there is its Base64 text. In `multipart/form-data` a field is a part without
//! `Content-Type`, and a file's part carries its octets, its name and the media type
//! `partMedia` gives it, or `application/octet-stream`. The adapter writes both contents
//! itself, so the client sends them as they are.
use super::*;
use crate::{
    Remedy,
    binding::{BindingData, FORM_DATA},
    request::{FormValues, Native},
    stop::classified,
};
use dynamic_openapi_client::{Document, Operation, graph::ReferenceKind};
use std::collections::{BTreeMap, btree_map::Entry};

const URLENCODED: &str = "application/x-www-form-urlencoded";
const MULTIPART: &str = "multipart/form-data";
/// What a file part is labelled without a `partMedia` entry.
const UNKNOWN_FILE: &str = "application/octet-stream";

/// The `formData` parameters of a target and the effective `consumes`.
pub(crate) struct FormData {
    /// The parameters in the effective order.
    pub fields: Vec<FormParameter>,
    /// Each parameter's position by its name.
    places: BTreeMap<String, usize>,
    /// The `consumes` entries that are media types or ranges, each as written.
    entries: Vec<(String, Media)>,
    /// Every text `consumes` lists, for a message.
    written: Vec<String>,
    /// Where the effective `consumes` is, or the operation without one.
    consumes: String,
}
/// One effective `formData` parameter.
pub(crate) struct FormParameter {
    pub name: String,
    /// Its resolved Parameter Object.
    pub declaration: Value,
    /// Whether its `type` is `file`.
    pub file: bool,
    pub required: bool,
}

/// Why no form can be sent: the reason, its class, what it says and what to change.
pub(crate) type Unsent = (&'static str, RefusalClass, Message, Remedy);

/// The media type a form goes as.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Sent<'a> {
    pub media: &'a str,
    pub multipart: bool,
}

impl FormData {
    /// The target's effective `formData` parameters, or `None` without any. A Path Item's
    /// parameter the Operation declares again keeps its place.
    pub fn read(document: &Document, operation: &Operation) -> Option<Self> {
        let text =
            |value: &Value, key: &str| value.get(key).and_then(|v| v.as_str().map(str::to_owned));
        let lists = operation.inspect();
        let mut fields: Vec<FormParameter> = Vec::new();
        let mut places = BTreeMap::new();
        for list in [lists.path_parameters, lists.parameters] {
            for entry in list.iter().flat_map(|l| l.elements().into_iter().flatten()) {
                let Ok(declaration) =
                    crate::analysis::resolved(document, &entry, ReferenceKind::Parameter)
                else {
                    continue;
                };
                if text(&declaration, "in").as_deref() != Some(FORM_DATA) {
                    continue;
                }
                let Some(name) = text(&declaration, "name") else {
                    continue;
                };
                let field = FormParameter {
                    file: text(&declaration, "type").as_deref() == Some("file"),
                    required: declaration.get("required").and_then(|v| v.as_bool()) == Some(true),
                    name,
                    declaration,
                };
                match places.entry(field.name.clone()) {
                    Entry::Occupied(at) => fields[*at.get()] = field,
                    Entry::Vacant(at) => {
                        at.insert(fields.len());
                        fields.push(field);
                    }
                }
            }
        }
        if fields.is_empty() {
            return None;
        }
        let consumes = crate::analysis::consumes(document, operation);
        let written: Vec<_> = (consumes
            .as_ref()
            .and_then(Value::elements)
            .into_iter()
            .flatten())
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect();
        Some(Self {
            entries: (written.iter())
                .filter_map(|text| Some((text.clone(), Media::parse(text)?)))
                .collect(),
            written,
            consumes: consumes.map_or_else(
                || operation.value().location().pointer,
                |consumes| consumes.location().pointer,
            ),
            fields,
            places,
        })
    }

    pub fn retained_bytes(&self) -> usize {
        crate::analysis::kept(self.places.keys(), 128)
            + crate::analysis::kept(self.entries.iter().map(|(text, _)| text), 128)
            + crate::analysis::kept(&self.written, 32)
            + self.consumes.len()
    }

    /// Whether `name` is a `type: file` parameter.
    pub fn file(&self, name: &str) -> bool {
        self.places
            .get(name)
            .is_some_and(|&at| self.fields[at].file)
    }

    /// The effective `consumes` entries, as a message lists them.
    pub fn entries(&self) -> Message {
        Message::list(&self.written)
    }
    /// Whether `consumes` has any entry.
    fn declared(&self) -> bool {
        !self.written.is_empty()
    }
    /// Whether its sole entry is no media type, so that the binding's `media` supplies the type
    /// (OA20-027, OA31-033).
    fn sole_malformed(&self) -> bool {
        self.entries.is_empty()
            && (self.written.first()).is_some_and(|one| self.written.iter().all(|text| text == one))
    }

    /// The spelling of the form type `essence` that `consumes` admits: the one entry of that
    /// type as written, or the bare type where a range or no entry admits it. `Err` when
    /// entries of that type differ in their parameters.
    fn admitted<'a>(&'a self, essence: &'static str) -> Result<Option<&'a str>, ()> {
        if !self.declared() {
            return Ok(Some(essence));
        }
        let bare = Media::parse(essence).expect("a form media type");
        let mut same: Vec<_> = (self.entries.iter())
            .filter(|(_, media)| media.essence() == essence)
            .collect();
        same.dedup_by(|a, b| a.1.identity(&b.1).is_eq());
        match same.as_slice() {
            [(written, _)] => Ok(Some(written.trim_matches([' ', '\t']))),
            [] => {
                let admits = |(_, range): &(String, Media)| range.rank(&bare).is_some();
                Ok(self.entries.iter().any(admits).then_some(essence))
            }
            several => (several.iter())
                .any(|(_, media)| media.parameters().next().is_none())
                .then_some(Some(essence))
                .ok_or(()),
        }
    }

    /// The media type the form goes as, from the binding's `media` when it names one.
    /// `file` says whether the content holds a file.
    pub fn elect<'a>(&'a self, media: Option<&'a str>, file: bool) -> Result<Sent<'a>, Unsent> {
        let consumes = || Remedy::description(self.consumes.clone());
        if self.entries.iter().any(|(_, media)| media.defective()) {
            return Err((
                "request-media-unchosen",
                RefusalClass::Unusable,
                message!(
                    "The effective consumes {} holds an entry with a boundary parameter, so no form can be sent (OA31-035).",
                    self.entries()
                ),
                consumes(),
            ));
        }
        let sent = |media: &'a str, multipart| {
            if multipart && !client_charset(media) {
                return Err((
                    "body-unsendable",
                    RefusalClass::NotSupported,
                    message!(
                        "The media type {:?} names a charset other than UTF-8, which the client does not write.",
                        media
                    ),
                    Remedy::implementation("the declared form"),
                ));
            }
            Ok(Sent { media, multipart })
        };
        if let Some(media) = media {
            let chosen = Media::parse(media).filter(|chosen| {
                !self.declared()
                    || self.sole_malformed()
                    || self
                        .entries
                        .iter()
                        .any(|(_, key)| key.rank(chosen).is_some())
            });
            return match chosen.as_ref().map(|chosen| chosen.essence()) {
                Some(URLENCODED) => sent(media.trim_matches([' ', '\t']), false),
                Some(MULTIPART) => sent(media.trim_matches([' ', '\t']), true),
                _ => Err((
                    "media-unmatched",
                    RefusalClass::Unusable,
                    if self.declared() {
                        message!(
                            "The binding names the request media {:?}. The operation's formData goes only as {} or {}, and as one the effective consumes {} admits (OA20-027, OA20-029).",
                            media,
                            Message::from(URLENCODED),
                            Message::from(MULTIPART),
                            self.entries()
                        )
                    } else {
                        message!(
                            "The binding names the request media {:?}. The operation's formData goes only as {} or {} (OA20-029).",
                            media,
                            Message::from(URLENCODED),
                            Message::from(MULTIPART)
                        )
                    },
                    Remedy::binding_data("/media"),
                )),
            };
        }
        let unchosen = |why: Message| {
            (
                "request-media-unchosen",
                RefusalClass::CannotBeSent,
                why,
                Remedy::binding_data("/media").stated(),
            )
        };
        if !self.declared() {
            return if self.fields.iter().any(|f| f.file) {
                sent(MULTIPART, true)
            } else {
                sent(URLENCODED, false)
            };
        }
        if self.sole_malformed() {
            return Err((
                "request-media-unchosen",
                RefusalClass::Unusable,
                message!(
                    "The effective consumes at {:?} lists only {}, which is no media type, so the binding's media must name {} or {} (OA20-027, OA20-029, OA31-033). Correcting that entry also settles it.",
                    &self.consumes,
                    self.entries(),
                    Message::from(URLENCODED),
                    Message::from(MULTIPART)
                ),
                Remedy::binding_data("/media").stated(),
            ));
        }
        let spelled = |essence: &'static str| {
            self.admitted(essence).map_err(|()| {
                unchosen(message!(
                    "The effective consumes {} lists {} with different parameters, so the binding's media must name one (OA20-029).",
                    self.entries(),
                    Message::from(essence)
                ))
            })
        };
        match (spelled(URLENCODED)?, spelled(MULTIPART)?) {
            (Some(media), None) => sent(media, false),
            (None, Some(media)) => sent(media, true),
            (Some(_), Some(media)) if file => sent(media, true),
            (Some(_), Some(_)) => Err(unchosen(message!(
                "The effective consumes {} admits both {} and {}, and a form without a file can go as either, so the binding's media must name one (OA20-029).",
                self.entries(),
                Message::from(URLENCODED),
                Message::from(MULTIPART)
            ))),
            (None, None) => Err((
                "request-media-unchosen",
                RefusalClass::CannotBeSent,
                message!(
                    "The operation's formData goes only as {} or {}, and the effective consumes {} admits neither (OA20-029).",
                    Message::from(URLENCODED),
                    Message::from(MULTIPART),
                    self.entries()
                ),
                consumes(),
            )),
        }
    }

    /// Why a form cannot go under `media`, for one with a file or one without, and whether
    /// that leaves nothing a call can send: every call gives a required parameter a value.
    pub fn unsendable(&self, media: Option<&str>) -> Option<(Unsent, bool)> {
        let files = self.fields.iter().any(|f| f.file);
        let always = self.fields.iter().any(|f| f.file && f.required);
        let forms = [(false, !always), (true, files)];
        let sent: Vec<_> = (forms.into_iter().filter(|(_, can)| *can))
            .map(|(file, _)| self.elect(media, file))
            .collect();
        let every = self.fields.iter().any(|f| f.required) && sent.iter().all(Result::is_err);
        sent.into_iter()
            .find_map(Result::err)
            .map(|why| (why, every))
    }

    /// The files a pull tells the author how to name: those of a form sent as
    /// `multipart/form-data`.
    pub fn sent_files(&self, media: Option<&str>) -> Vec<FormFile> {
        if !self.elect(media, true).is_ok_and(|sent| sent.multipart) {
            return Vec::new();
        }
        (self.fields.iter().filter(|field| field.file))
            .map(|field| FormFile {
                name: field.name.clone(),
                array: false,
                blob: true,
            })
            .collect()
    }

    /// Why a `filename` slot for `name` makes the binding unusable: it names no `type: file`
    /// parameter, or the form cannot go as `multipart/form-data` (OA20-020).
    pub fn misplaced_name(&self, name: &str, media: Option<&str>) -> Option<Message> {
        if !self.file(name) {
            return Some(message!(
                "The binding's filename slot {:?} names no formData parameter of type file (OA20-020).",
                name
            ));
        }
        let sent = self
            .elect(media, true)
            .ok()
            .filter(|sent| !sent.multipart)?;
        Some(message!(
            "The binding's filename slot {:?} names a file, and only multipart/form-data carries a file name. The form is sent as {:?} (OA20-020).",
            name,
            sent.media
        ))
    }

    /// Why `partMedia` makes a binding that sends `sent` unusable (OA20-029).
    fn part_media_problem(&self, sent: &Sent<'_>, parts: JsonRef<'_>) -> Option<(Message, Remedy)> {
        for part in parts.members().into_iter().flatten() {
            let name = part.name.as_str().expect("validated partMedia name");
            let why = if !self.file(&name) {
                message!(
                    "The binding's partMedia names {:?}, which is no formData parameter of type file (OA20-029).",
                    &*name
                )
            } else if !sent.multipart {
                message!(
                    "The binding's partMedia names the file {:?}, and the form is sent as {:?}, which gives a file no media type (OA20-029).",
                    &*name,
                    sent.media
                )
            } else {
                continue;
            };
            let slot = format!("/partMedia/{}", crate::request::pointer_token(&name));
            return Some((why, Remedy::binding_data(slot)));
        }
        None
    }

    /// The content of the form `native` gives and the `Content-Type` it is sent with.
    pub fn content(
        &self,
        native: &Native<'_>,
        profile: &crate::analysis::Profile,
        data: &BindingData<'_>,
        limits: &Limits,
    ) -> Result<(String, Vec<u8>), Stop> {
        let values = native.form_values(profile);
        let file = (self.fields.iter()).any(|f| f.file && values.get(&f.name).is_some());
        let sent = (self.elect(data.media.as_deref(), file))
            .map_err(|(code, class, why, remedy)| classified(code, why, Some(class), remedy))?;
        if let Some((why, remedy)) =
            (data.part_media).and_then(|parts| self.part_media_problem(&sent, parts))
        {
            return Err(crate::stop::refused_because(
                "part-media-unmatched",
                why,
                remedy,
            ));
        }
        let names = native.file_names()?;
        if !sent.multipart {
            names.none(message!(
                "the form is sent as {}, and only multipart/form-data carries a file name",
                sent.media
            ))?;
        }
        for (member, name) in names.iter() {
            let why = if !self.file(member) {
                "it is no formData parameter of type file"
            } else if values.get(member).is_none() {
                "the request gives no value for that parameter"
            } else if matches!(name.given, Names::Items(_)) {
                "the parameter is one file, which takes one string"
            } else {
                continue;
            };
            return Err(name.refused(member, why));
        }
        if sent.multipart {
            self.multipart(sent.media, &values, data, &names, limits)
        } else {
            let text = self.urlencoded(&values, limits)?;
            Ok((sent.media.to_owned(), text.into_bytes()))
        }
    }

    fn urlencoded(&self, values: &FormValues<'_>, limits: &Limits) -> Result<String, Stop> {
        let mut out = Urlencoded {
            text: String::new(),
            budget: Budget::new(limits),
        };
        for field in &self.fields {
            let Some(texts) = values.texts(&field.name, field.file, limits)? else {
                continue;
            };
            for text in texts {
                let text = line_breaks(text);
                let written = out.field().and_then(|()| {
                    out.component(field.name.as_bytes(), UrlEncoding::Form)?;
                    out.raw("=")?;
                    out.component(text.as_bytes(), UrlEncoding::Form)
                });
                if written.is_none() {
                    return Err(values.refused(&field.name, out.budget.problem()));
                }
            }
        }
        Ok(out.text)
    }

    fn multipart(
        &self,
        media: &str,
        values: &FormValues<'_>,
        data: &BindingData<'_>,
        names: &FileNames,
        limits: &Limits,
    ) -> Result<(String, Vec<u8>), Stop> {
        let mut budget = Budget::new(limits);
        let mut charges = Charges::default();
        let mut fields = Vec::new();
        let charset =
            (values.get("_charset_")).and_then(|value| Some(value.as_str()?.to_ascii_lowercase()));
        let ascii = charset.as_deref() == Some("us-ascii");
        if charset.is_some_and(|charset| !matches!(&*charset, "utf-8" | "us-ascii")) {
            let why = "it names a charset other than utf-8 or us-ascii for the form (OA31-074)";
            return Err(values.refused("_charset_", why.into()));
        }
        for field in &self.fields {
            let name = &field.name;
            let parts = if field.file {
                let Some(value) = values.get(name) else {
                    continue;
                };
                let octets = crate::content::decoded(value, budget.remaining(), limits.body_bytes)
                    .map_err(|why| values.refused(name, why))?;
                let given = names.get(name);
                if let Some(given) = given.filter(|given| ascii && !given.ascii()) {
                    return Err(given.refused(
                        name,
                        "it is not ASCII, and the form's _charset_ is US-ASCII (OA31-074)",
                    ));
                }
                let filename = match given.map(|given| &given.given) {
                    Some(Names::One(given)) => Cow::Owned(given.clone()),
                    _ => Cow::Borrowed(BLOB),
                };
                let media = (data.part_media)
                    .and_then(|parts| parts.get(name)?.as_str().map(Cow::into_owned))
                    .unwrap_or_else(|| UNKNOWN_FILE.to_owned());
                vec![MediaPart {
                    media: Some(media),
                    payload: Payload::Octets(octets),
                    filename: Some(filename),
                }]
            } else {
                let Some(texts) = values.texts(name, false, limits)? else {
                    continue;
                };
                if ascii && texts.iter().any(|text| !text.is_ascii()) {
                    return Err(values.refused(name, MULTIPART_ASCII.into()));
                }
                (texts.into_iter())
                    .map(|text| MediaPart {
                        media: None,
                        payload: Payload::Octets(text.into_owned().into_bytes()),
                        filename: None,
                    })
                    .collect()
            };
            if !part_name(name) {
                return Err(values.refused(name, part_name_problem(name)));
            }
            charges.collide(name.as_bytes(), limits.boundary_attempts);
            for part in &parts {
                let Payload::Octets(octets) = &part.payload else {
                    unreachable!("a Swagger form part is octets");
                };
                let labels = [part.media.as_deref(), part.filename.as_deref()];
                let labels = labels.into_iter().flatten();
                for label in labels.clone() {
                    charges.collide(label.as_bytes(), limits.boundary_attempts);
                }
                charges.collide(octets, limits.boundary_attempts);
                let labelled = labels
                    .map(str::len)
                    .sum::<usize>()
                    .saturating_add(name.len());
                let framing = PART_FRAMING
                    + part.media.as_ref().map_or(0, |_| CONTENT_TYPE_FRAMING)
                    + part.filename.as_ref().map_or(0, |_| FILENAME_FRAMING);
                let charged = budget
                    .part()
                    .and_then(|()| budget.metadata(labelled))
                    .and_then(|()| {
                        let octets = octets.len().saturating_add(framing);
                        budget.bytes(octets.saturating_add(labelled))
                    });
                if charged.is_none() {
                    return Err(values.refused(name, budget.problem()));
                }
            }
            fields.push(Field {
                name: name.clone(),
                content: FieldContent::Parts {
                    parts,
                    array: false,
                },
            });
        }
        let whole = |why: Unsendable| {
            classified(
                "body-unsendable",
                message!(
                    "The form cannot be sent as {:?}: {}.",
                    media,
                    &why.reason.message
                ),
                why.reason.class,
                match why.reason.limit {
                    Some(setting) => Remedy::implementation_limit(setting),
                    None => Remedy::input(""),
                },
            )
        };
        if fields.is_empty() {
            return Err(whole(Unsendable::empty_multipart()));
        }
        let mut attempt = 0u64;
        while charges.collisions.contains(&attempt) {
            attempt += 1;
        }
        let attempt = usize::try_from(attempt)
            .ok()
            .filter(|attempt| *attempt < limits.boundary_attempts)
            .ok_or_else(|| past("limits.boundary_attempts", limits.boundary_attempts));
        let attempt = budget
            .bytes(CLOSE_FRAMING)
            .ok_or_else(|| budget.problem())
            .and(attempt)
            .map_err(|why| whole(Unsendable::body(why)))?;
        let (octets, boundary) = frame_parts(fields, attempt);
        Ok((format!("{media}; boundary={boundary}"), octets))
    }
}

/// A URL-encoded value's line breaks, each CR LF, CR or LF, as CR LF (OA31-081).
fn line_breaks(text: Cow<'_, str>) -> Cow<'_, str> {
    if !text.contains(['\r', '\n']) {
        return text;
    }
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    Cow::Owned(text.replace('\n', "\r\n"))
}
