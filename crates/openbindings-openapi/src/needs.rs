//! What a target's declarations need that this implementation was not given.
//!
//! The adapter fetches nothing: an external reference resolves only to a representation the
//! host supplied for its URI (OA31-016), and one to any other resource does not resolve
//! here, though dereferencing its URI might obtain it (OA31-020). An embedded description
//! without `location` has a private base for its 3.1 Schema Objects (OA31-011). A relative
//! OpenAPI reference that needs a document base still lacks one. A pull's report names
//! each unresolved reference and its source pointer where it leaves a target out or a
//! schema unprojected. Messages keep the reference fragment. Resource targets and
//! messages omit userinfo.
use crate::Message;
use crate::{Error, Kind, analysis, check};
use dynamic_openapi_client::{
    Diagnostic, Document, Operation,
    diagnostics::Code,
    exact::{Value, ValueKind},
    graph::{ReferenceKind, ResourceNeedKind},
};
use openbindings::WorkControl;
use std::{cmp::Ordering, collections::BTreeSet};

/// The unavailable resource on the Path Item's reference chain, if any.
pub(crate) fn path_item(document: &Document, item: &Value) -> Option<Needs> {
    let reference = item.get("$ref")?;
    let diagnostic = analysis::resolved(document, item, ReferenceKind::PathItem).err()?;
    let mut needs = Needs::default();
    needs.note(&diagnostic, Some(&reference));
    (!needs.resources.is_empty()).then_some(needs)
}

/// A Path Item's reference that no file could satisfy, because it is not a reference.
pub(crate) struct MalformedReference {
    /// The cause and, where one can be given, the spelling that repairs it.
    pub cause: Message,
    pub remedy: crate::Remedy,
}

/// The malformed reference on the Path Item's reference chain, if that is what keeps it
/// from being read.
pub(crate) fn malformed_path_item(document: &Document, item: &Value) -> Option<MalformedReference> {
    item.get("$ref")?;
    let diagnostic = analysis::resolved(document, item, ReferenceKind::PathItem).err()?;
    if diagnostic.code() != Code::InvalidReference {
        return None;
    }
    // A chain can break at a later reference than the Path Item's own, in another file.
    // A diagnostic identifies a YAML file by its authored text, not its JSON form.
    let source = diagnostic.source_context()?.id;
    let resource = document.resources().find(|resource| {
        let trace = resource.root().source_trace();
        trace.authored.unwrap_or(trace.representation).context().id == source
    })?;
    let pointer = &diagnostic.location()?.pointer;
    let reference = resource.root().pointer(pointer).ok()?;
    let mut cause = match reference.as_str() {
        Some(spelling) => malformed(spelling),
        None => "a reference must be text.".into(),
    };
    let mut remedy = crate::Remedy::description(pointer.clone());
    if resource.id() != document.entry_resource().id() {
        let file = resource.retrieval_uri().map_or_else(
            || "another supplied file".into(),
            |uri| message!("{:?}", display_uri(uri)),
        );
        cause.push(&message!(" Correct {:?} in {}.", pointer, file));
        remedy = remedy.stated();
    }
    Some(MalformedReference { cause, remedy })
}

/// Why `spelling` is no reference to a Path Item, and how to write it.
fn malformed(spelling: &str) -> Message {
    if fluent_uri::UriRef::parse(spelling).is_ok() {
        return message!(
            "the part of {:?} after \"#\" is not a JSON Pointer, which starts with \"/\".",
            display_uri(spelling)
        );
    }
    let refused = |c: char| !c.is_ascii_graphic() || "\"<>\\^`{|}".contains(c);
    if let Some(first) = spelling.chars().find(|c| refused(*c)) {
        let mut repaired = String::new();
        for c in spelling.chars() {
            match c {
                '\\' => repaired.push('/'),
                c if refused(c) => {
                    for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                        repaired.push_str(&format!("%{byte:02X}"));
                    }
                }
                c => repaired.push(c),
            }
        }
        if fluent_uri::UriRef::parse(repaired.as_str()).is_ok() {
            return message!(
                "in {:?}, {:?} is not allowed in a URI. Write the reference as {:?}.",
                display_uri(spelling),
                first.to_string(),
                display_uri(&repaired)
            );
        }
    }
    message!("{:?} is not a valid URI reference.", display_uri(spelling))
}

pub(crate) const PATH_ITEM_RESOURCE_MISSING: &str = "path-item-resource-missing";

pub(crate) fn bound_path_item(path: &str, needs: &Needs) -> (Message, crate::Remedy) {
    let remedy = needs.remedy().expect("what the Path Item needs");
    let message = message!(
        "The source cannot establish the binding's target at {:?}. {}",
        path,
        needs.sentence().unwrap_or_default()
    );
    (message, remedy)
}

/// Pull lists each distinct fact once, in display order.
#[derive(Clone, Debug)]
struct Fact(Message);

impl PartialEq for Fact {
    fn eq(&self, other: &Self) -> bool {
        *self.0 == *other.0
    }
}
impl Eq for Fact {}
impl PartialOrd for Fact {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Fact {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

/// The resources and base-less references a set of declarations needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    /// One sentence per source location and cause, including the keyword pointer.
    facts: BTreeSet<Fact>,
    first_pointer: Option<String>,
    /// A text representation to check only when no other declaration needs repair.
    text_pointer: Option<String>,
    /// Whether a keyword was left out.
    pub(crate) omitted_constraint: bool,
    /// Fragment-free resource names at unresolved external edges.
    pub(crate) resources: BTreeSet<String>,
}
impl Needs {
    fn fact(&mut self, message: Message) {
        self.facts.insert(Fact(message));
    }

    /// Record the unresolved reference at its source pointer and any missing resource.
    pub fn note(&mut self, diagnostic: &Diagnostic, reference: Option<&Value>) {
        // A protocol reference may lead through several Reference Objects.
        // Use the edge that actually needs the missing resource.
        let source = diagnostic.resource_need().map(|need| need.source());
        let edge = source.and_then(|value| {
            if value.as_str().is_some() {
                Some(value)
            } else {
                value.get("$ref")
            }
        });
        let Some(reference) = edge.as_ref().or(reference) else {
            return;
        };
        let Some(spelling) = reference.as_str() else {
            return;
        };
        let at = reference.location().pointer;
        let pointer = quoted_pointer(&at);
        self.first_pointer.get_or_insert(at);
        let reason = if let Some(uri) = diagnostic
            .resource_need()
            .filter(|need| need.kind() == ResourceNeedKind::Bytes)
            .and_then(|need| need.requested_uri())
        {
            let uri = without_userinfo(uri);
            self.resources.insert(uri.clone());
            let full = spelling
                .split_once('#')
                .map_or(uri.clone(), |(_, fragment)| format!("{uri}#{fragment}"));
            message!(
                "The reference {:?} at {} needs a resource the source did not supply (OA31-016, OA31-020).",
                display_uri(&full),
                pointer
            )
        } else if let Some(
            dynamic_openapi_client::diagnostics::DiagnosticReason::IdentityCollision { previous },
        ) = diagnostic.reason()
        {
            let first = &previous.location().pointer;
            let second = &(diagnostic.location())
                .expect("located duplicate identity")
                .pointer;
            if first.is_empty() && second.is_empty() {
                message!(
                    "The reference {:?} at {} names two documents (OA32-010).",
                    display_uri(spelling),
                    pointer
                )
            } else {
                message!(
                    "The schema identifier {:?} referenced at {} is declared at both {:?} and {:?} (OA32-010).",
                    display_uri(spelling),
                    pointer,
                    first,
                    second
                )
            }
        } else if diagnostic.code() == Code::MissingResourceBase {
            let resource = spelling.split('#').next().unwrap_or_default();
            if !resource.is_empty() {
                self.resources.insert(without_userinfo(resource));
            }
            let quoted = crate::stop::quoted(&display_uri(spelling));
            message!(
                "The relative reference {} at {} has no base (OA31-020).",
                quoted,
                pointer
            )
        } else {
            message!(
                "The reference {:?} at {} {}.",
                display_uri(spelling),
                pointer,
                Message::from(match diagnostic.code() {
                    Code::ReferenceCycle => "leads into a reference cycle",
                    _ => "could not be resolved",
                })
            )
        };
        self.fact(reason);
    }
    /// Explain a failed schema edge in its lexical resource, which may start at an enclosing $id.
    pub fn schema_edge(
        &mut self,
        diagnostic: &Diagnostic,
        edge: &dynamic_openapi_client::schema::SchemaReference,
        kind: Kind,
    ) {
        let reference = edge.authored();
        if diagnostic.code() == Code::IdentityCollision {
            self.note(diagnostic, Some(&reference));
            return;
        }
        let schema = edge.source();
        let spelling = reference.as_str().unwrap_or_default();
        let root = schema.schema_resource_root();
        let at = reference.location().pointer;
        let pointer = quoted_pointer(&at);
        self.first_pointer.get_or_insert(at);
        // A private schema base has no URI the client can give the host in a
        // Bytes need. Keep the fragment-free name from the authored reference.
        if diagnostic.code() == Code::MissingReference
            && schema.effective_base().is_none()
            && let Ok(uri) = fluent_uri::UriRef::parse(spelling)
            && uri.scheme().is_none()
            && !uri.path().as_str().is_empty()
        {
            self.resources.insert(without_userinfo(
                spelling.split('#').next().unwrap_or_default(),
            ));
        }
        if kind != Kind::OpenApi30
            && spelling.starts_with('#')
            && let Some(fragment) = fluent_uri::UriRef::parse(spelling)
                .ok()
                .and_then(|uri| uri.fragment())
                .and_then(|f| f.decode().to_string().ok())
            && root.pointer(&fragment).is_ok()
            && fragment.match_indices("/definitions/").any(|(at, _)| {
                let parent = format!("{}{}", root.location().pointer, &fragment[..at]);
                schema.resource().schema_at(&parent).is_ok()
            })
        {
            self.fact(
                message!("The reference {:?} at {} points under definitions, and JSON Schema 2020-12 keeps schemas under $defs (OA31-019).", display_uri(spelling), pointer),
            );
        } else if kind != Kind::OpenApi30
            && spelling.starts_with('#')
            && root.get("$id").is_some()
            && let Some(base) = schema.effective_base()
            && let Ok(full) = dynamic_openapi_client::uri::resolve(spelling, base)
        {
            self.fact(
                message!("The reference at {} resolves against the enclosing $id to {:?}, where there is no schema (OA31-019).", pointer, display_uri(&full)),
            );
        } else {
            self.note(diagnostic, Some(&reference));
        }
    }

    pub fn unread(&mut self, pointer: &str) {
        self.first_pointer.get_or_insert_with(|| pointer.to_owned());
        self.fact(message!(
            "The declaration at {:?} could not be read.",
            pointer
        ));
    }
    fn text_fact(pointer: &str) -> Message {
        message!(
            "Pull leaves out the text parameter's schema at {}, which excludes strings.",
            quoted_pointer(pointer)
        )
    }
    pub fn text_parameter(&mut self, pointer: &str) {
        self.text_pointer.get_or_insert_with(|| pointer.to_owned());
        self.fact(Self::text_fact(pointer));
    }
    pub fn omitted(&mut self, pointer: &str) {
        self.omitted_constraint = true;
        self.first_pointer.get_or_insert_with(|| pointer.to_owned());
        self.fact(message!(
            "The operation does not check the schema constraint at {:?}.",
            pointer
        ));
    }
    pub fn extend(&mut self, other: &Self) {
        self.facts.extend(other.facts.iter().cloned());
        if self.first_pointer.is_none() {
            self.first_pointer.clone_from(&other.first_pointer);
        }
        if self.text_pointer.is_none() {
            self.text_pointer.clone_from(&other.text_pointer);
        }
        self.omitted_constraint |= other.omitted_constraint;
        self.resources.extend(other.resources.iter().cloned());
    }
    /// Supply the first resource that is missing.
    pub fn resource_remedy(&self) -> Option<crate::Remedy> {
        self.resources.first().map(crate::Remedy::resource)
    }
    /// A text parameter alone points to the representation to check. It does
    /// not establish that the description needs correction.
    pub fn remedy(&self) -> Option<crate::Remedy> {
        self.resource_remedy().or_else(|| {
            let location = crate::Remedy::description(self.pointer()?.to_owned());
            Some(if self.first_pointer.is_none() {
                location.stated()
            } else {
                location
            })
        })
    }
    pub fn pointer(&self) -> Option<&str> {
        self.first_pointer
            .as_deref()
            .or(self.text_pointer.as_deref())
    }
    /// Show two facts and count the rest. For a conditional text remedy the
    /// fact itself is the only place the reader sees the target.
    pub fn sentence(&self) -> Option<Message> {
        const SHOWN: usize = 2;
        let review = self
            .text_pointer
            .as_deref()
            .filter(|_| self.first_pointer.is_none() && self.resources.is_empty());
        let target = review
            .filter(|_| self.facts.len() > SHOWN)
            .map(|pointer| Fact(Self::text_fact(pointer)))
            .filter(|chosen| !self.facts.iter().take(SHOWN).any(|fact| fact == chosen));
        let shown = target.iter().chain(&self.facts).take(SHOWN);
        let mut said = Message::join(shown.map(|f| f.0.clone()), " ");
        if review.is_some() && self.facts.len() == SHOWN + 1 {
            said.push_str(" There is one more.");
        } else if self.facts.len() > SHOWN {
            said.push(&message!(" There are {} more.", self.facts.len() - SHOWN));
        }
        if self.text_pointer.is_some() {
            said.push_str(" Text parameters carry strings, numbers or booleans (OA31-063).");
            if review.is_some() {
                said.push_str(" Check the service's text format. Revise the schema only if it misstates that format.");
            }
        }
        (!said.is_empty()).then_some(said)
    }
}

/// A URI without its userinfo, which may hold a credential and which a reference that
/// resolves never carries (OA31-020).
pub(crate) fn without_userinfo(uri: &str) -> String {
    if !uri.contains('@') {
        return uri.to_owned();
    }
    // Account for the whitespace and slash forms the URL parser accepts, even
    // when the kind refuses the resulting server. Keep the spelling otherwise.
    let cleaned = uri
        .trim_matches(|c: char| c <= ' ')
        .replace(['\t', '\n', '\r'], "");
    let slash = |c| matches!(c, '/' | '\\');
    let special = |scheme: &str| {
        ["http", "https", "ws", "wss", "ftp", "file"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
    };
    let (rest, special_authority) = if cleaned.starts_with(slash) && cleaned[1..].starts_with(slash)
    {
        (cleaned.trim_start_matches(slash), true)
    } else if let Some((scheme, rest)) = cleaned.split_once(':') {
        if special(scheme) {
            (rest.trim_start_matches(slash), true)
        } else if let Some(rest) = rest.strip_prefix("//") {
            (rest, false)
        } else {
            return uri.to_owned();
        }
    } else {
        return uri.to_owned();
    };
    let end = rest
        .find(|c| matches!(c, '/' | '?' | '#') || (special_authority && c == '\\'))
        .unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => {
            let prefix = &cleaned[..cleaned.len() - rest.len()];
            format!("{prefix}{}", &rest[at + 1..])
        }
        None => uri.to_owned(),
    }
}

/// A URI for a diagnostic. Query names and delimiters stay visible, and the fragment
/// keeps identifying the referenced declaration. Never use this spelling to load a resource.
pub(crate) fn display_uri(uri: &str) -> String {
    let uri = without_userinfo(uri);
    let (address, fragment) = uri.split_once('#').unwrap_or((&uri, ""));
    let Some((prefix, query)) = address.split_once('?') else {
        return uri;
    };
    let mut masked = String::from(prefix);
    masked.push('?');
    for pair in query.split_inclusive(['&', ';']) {
        let delimiter = pair.ends_with(['&', ';']);
        let value = &pair[..pair.len() - usize::from(delimiter)];
        if let Some((name, _)) = value.split_once('=') {
            masked.push_str(name);
            masked.push('=');
        }
        if !value.is_empty() {
            masked.push_str("<masked>");
        }
        if delimiter {
            masked.push(char::from(pair.as_bytes()[pair.len() - 1]));
        }
    }
    if address.len() < uri.len() {
        masked.push('#');
        masked.push_str(fragment);
    }
    masked
}

/// A JSON Pointer for a text. A member name in it can be a URI, as the key of an OpenAPI 3.2
/// security requirement can (OA32-022), and is then written as [`display_uri`] writes it.
pub(crate) fn display_pointer(pointer: &str) -> std::borrow::Cow<'_, str> {
    if !pointer.contains('@') && !pointer.contains(":~1~1") {
        return pointer.into();
    }
    let tokens = pointer.split('/').map(|token| {
        let name = token.replace("~1", "/").replace("~0", "~");
        if name.contains("://") || without_userinfo(&name) != name {
            crate::request::pointer_token(&display_uri(&name))
        } else {
            token.to_owned()
        }
    });
    tokens.collect::<Vec<_>>().join("/").into()
}

/// A pointer for a message, quoted. A pointer that is quoted before it is cleaned is one no more.
pub(crate) fn quoted_pointer(pointer: &str) -> String {
    crate::stop::quoted(&display_pointer(pointer))
}

/// A value for a message, whatever it is: a pointer as [`display_pointer`] writes it, and no URI
/// with its userinfo.
pub(crate) fn display_value(value: &str) -> std::borrow::Cow<'_, str> {
    if value.starts_with('/') && !value.starts_with("//") {
        display_pointer(value)
    } else if value.contains('@') {
        without_userinfo(value).into()
    } else {
        value.into()
    }
}

/// What the declarations a target depends on (OA31-023) need: its parameters at both
/// levels and their schemas, its request body and its media's schemas, its Response
/// Objects, and the security schemes its requirements name. Each declaration and schema is
/// visited once, so the work is linear in the declarations the target reaches.
pub(crate) fn of_target(
    document: &Document,
    operation: &Operation,
    kind: Kind,
    control: &dyn WorkControl,
) -> Result<Needs, Error> {
    let mut walk = Walk::new(document, kind, control);
    let declared = operation.inspect();
    for list in [&declared.path_parameters, &declared.parameters]
        .into_iter()
        .flatten()
    {
        for entry in list.elements().into_iter().flatten() {
            if let Some(parameter) = walk.protocol(&entry, ReferenceKind::Parameter)? {
                if let Some(schema) = parameter.get("schema") {
                    walk.schema(&schema)?;
                }
                walk.content(&parameter)?;
            }
        }
    }
    if let Some(body) = &declared.request_body {
        walk.body(body)?;
    }
    if let Some(responses) = &declared.responses {
        for (_, response) in responses.members().into_iter().flatten() {
            walk.protocol(&response, ReferenceKind::Response)?;
        }
    }
    // Scheme names resolve against the entry document's Components Object (OA31-022).
    let schemes = document
        .root()
        .get("components")
        .and_then(|c| c.get("securitySchemes"));
    for alternative in declared
        .security
        .iter()
        .flat_map(|s| s.elements().into_iter().flatten())
    {
        for (name, _) in alternative.members().into_iter().flatten() {
            if let Some(scheme) = schemes.as_ref().and_then(|s| s.get(name)) {
                walk.protocol(&scheme, ReferenceKind::SecurityScheme)?;
            }
        }
    }
    Ok(walk.needs)
}

/// What a target's request body needs: the Request Body Object and its media's schemas.
pub(crate) fn of_body(
    document: &Document,
    operation: &Operation,
    kind: Kind,
    control: &dyn WorkControl,
) -> Result<Needs, Error> {
    let mut walk = Walk::new(document, kind, control);
    if let Some(body) = &operation.inspect().request_body {
        walk.body(body)?;
    }
    Ok(walk.needs)
}

/// One walk over declarations, collecting what they need.
struct Walk<'a> {
    document: &'a Document,
    kind: Kind,
    control: &'a dyn WorkControl,
    needs: Needs,
    /// Each schema visited, by its source and pointer.
    seen: BTreeSet<(usize, String)>,
}
impl<'a> Walk<'a> {
    fn new(document: &'a Document, kind: Kind, control: &'a dyn WorkControl) -> Self {
        Self {
            document,
            kind,
            control,
            needs: Needs::default(),
            seen: BTreeSet::new(),
        }
    }
    /// The declaration at a protocol position of `kind`, through its reference, or `None`
    /// when the reference does not resolve, noting what it needs.
    fn protocol(&mut self, value: &Value, kind: ReferenceKind) -> Result<Option<Value>, Error> {
        check(self.control)?;
        if value.kind() != ValueKind::Object {
            return Ok(None);
        }
        match analysis::resolved(self.document, value, kind) {
            Ok(target) => Ok(Some(target)),
            Err(diagnostic) => {
                let reference = value.get("$ref");
                self.needs.note(&diagnostic, reference.as_ref());
                Ok(None)
            }
        }
    }
    fn body(&mut self, body: &Value) -> Result<(), Error> {
        if let Some(body) = self.protocol(body, ReferenceKind::RequestBody)? {
            self.content(&body)?;
        }
        Ok(())
    }
    /// The schemas of a declaration's `content` media.
    fn content(&mut self, declaration: &Value) -> Result<(), Error> {
        let content = declaration.get("content");
        for (_, media) in content
            .iter()
            .flat_map(|c| c.members().into_iter().flatten())
        {
            if let Some(schema) = media.get("schema") {
                self.schema(&schema)?;
            }
        }
        Ok(())
    }
    /// A schema and every schema it holds or its references reach, resolved through the
    /// client as a schema's references are: the nearest enclosing `$id`, then the
    /// document's base (OA31-019). An OpenAPI 3.0 Reference Object's siblings are ignored.
    fn schema(&mut self, schema: &Value) -> Result<(), Error> {
        let mut work = vec![schema.clone()];
        while let Some(value) = work.pop() {
            check(self.control)?;
            if value.kind() != ValueKind::Object
                || !self
                    .seen
                    .insert((value.source_context().id, value.location().pointer))
            {
                continue;
            }
            let reference = value.get("$ref").is_some();
            if (reference || value.get("$dynamicRef").is_some())
                && let Some(edges) = self.handle(&value).and_then(|h| h.references().ok())
            {
                for edge in edges {
                    match edge.resolve_static() {
                        Ok(resolved) => work.push(resolved.target().authored()),
                        Err(diagnostic) => {
                            self.needs.schema_edge(&diagnostic, &edge, self.kind);
                        }
                    }
                }
            }
            if self.kind == Kind::OpenApi30 && reference {
                continue;
            }
            work.extend(crate::projection::subschema_values(&value, self.kind));
        }
        Ok(())
    }
    /// The client's handle of a schema the description holds.
    fn handle(&self, value: &Value) -> Option<dynamic_openapi_client::schema::SchemaHandle> {
        let id = value.source_context().id;
        self.document
            .resources()
            .find(|r| r.root().source_context().id == id)?
            .schema_at(&value.location().pointer)
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn userinfo_is_never_named() {
        assert_eq!(
            without_userinfo("https://user:secret@example.test/a.json"),
            "https://example.test/a.json"
        );
        assert_eq!(
            without_userinfo("https://example.test/a@b.json"),
            "https://example.test/a@b.json"
        );
        for (uri, expected) in [
            ("https:///user:secret@host.test", "https:///host.test"),
            (r"\\user:secret@host.test/p", r"\\host.test/p"),
            (" https:/\t/user:secret@host.test", "https://host.test"),
            ("ftp:user:secret@host.test", "ftp:host.test"),
            ("custom://a@b@host.test/a@b", "custom://host.test/a@b"),
            ("urn:example:a", "urn:example:a"),
            ("/p/q@example.test", "/p/q@example.test"),
        ] {
            assert_eq!(without_userinfo(uri), expected);
        }
    }
    #[test]
    fn a_pointer_names_no_uri_with_its_userinfo() {
        for (pointer, expected) in [
            (
                "/security/0/https:~1~1user:secret@example.test~1a~0b.json?key=x#~1part",
                "/security/0/https:~1~1example.test~1a~0b.json?key=<masked>#~1part",
            ),
            (
                "/components/securitySchemes/https:~1~1user:secret@example.test/name",
                "/components/securitySchemes/https:~1~1example.test/name",
            ),
            // Not a URI: a path with a query, and a member name with an `@`.
            ("/paths/~1a@b?c=d/get", "/paths/~1a@b?c=d/get"),
            ("/components/schemas/a@b", "/components/schemas/a@b"),
        ] {
            assert_eq!(display_pointer(pointer), expected);
            assert_eq!(display_value(pointer), expected);
        }
        assert_eq!(
            display_value("https://user:secret@example.test/a?b=c"),
            "https://example.test/a?b=c"
        );
    }
}
