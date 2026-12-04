//! What a target's declarations need that this implementation was not given.
//!
//! The adapter fetches nothing: an external reference resolves only to a representation the
//! host supplied for its URI (OA31-016), and one to any other resource does not resolve
//! here, though dereferencing its URI might obtain it (OA31-020). A reference that needs a
//! base the document lacks, a relative one in a document embedded without `location`,
//! cannot be resolved at all (OA31-020). A pull's report names both where they leave a
//! target out or a schema unprojected. Each cause names the reference and its source
//! pointer. Resolved URIs keep the fragment and omit userinfo. If the missing base
//! belongs to the target schema's relative `$id`, report that identifier as written.
use crate::{Error, Kind, analysis, check};
use dynamic_openapi_client::{
    Diagnostic, Document, Operation,
    diagnostics::Code,
    exact::{Value, ValueKind},
    graph::{ReferenceKind, ResourceHandle, ResourceNeedKind},
};
use openbindings::WorkControl;
use std::collections::BTreeSet;

/// The resources and base-less references a set of declarations needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    /// One sentence per source location and cause, including the keyword pointer.
    facts: BTreeSet<String>,
    /// Fragment-free resource names at unresolved external edges.
    pub(crate) resources: BTreeSet<String>,
}
impl Needs {
    /// Record what a failed resolution names: the resource whose representation was not
    /// supplied; when a base the document lacks is needed for the `$id` of the schema the
    /// reference reaches, that `$id` as written, found among `resources`; or when the
    /// reference itself needs one, the reference as written (`reference`, when the caller
    /// holds it). Any other failure names nothing.
    pub fn note(
        &mut self,
        diagnostic: &Diagnostic,
        reference: Option<&Value>,
        resources: impl IntoIterator<Item = ResourceHandle>,
    ) {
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
        let pointer = crate::stop::quoted(&reference.location().pointer);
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
            format!(
                "The reference {} at {pointer} needs a resource the source did not supply (OA31-016, OA31-020).",
                crate::stop::quoted(&full)
            )
        } else if diagnostic.code() == Code::MissingResourceBase {
            if let Some(id) = relative_id(diagnostic, resources) {
                format!(
                    "The reference at {pointer} reaches a relative $id {} without a base (OA31-011).",
                    crate::stop::quoted(&id)
                )
            } else {
                let resource = spelling.split('#').next().unwrap_or_default();
                if !resource.is_empty() {
                    self.resources.insert(without_userinfo(resource));
                }
                format!(
                    "The relative reference {} at {pointer} has no base (OA31-020).",
                    crate::stop::quoted(&without_userinfo(spelling))
                )
            }
        } else {
            format!(
                "The reference {} at {pointer} could not be resolved.",
                crate::stop::quoted(&without_userinfo(spelling))
            )
        };
        self.facts.insert(reason);
    }
    pub fn omitted(&mut self, pointer: &str) {
        self.facts.insert(format!(
            "Pull left out the schema constraint at {}.",
            crate::stop::quoted(pointer)
        ));
    }
    pub fn extend(&mut self, other: &Self) {
        self.facts.extend(other.facts.iter().cloned());
        self.resources.extend(other.resources.iter().cloned());
    }
    /// Explain the remedy only for an offered input that needs another file.
    pub fn request_bundling(&mut self) {
        if !self.resources.is_empty() {
            self.facts.insert("This part of the input is unchecked. Bundle the description with the referenced files and pull it again to check the input against the projected schema.".to_owned());
        }
    }
    pub fn sentence(&self) -> Option<String> {
        (!self.facts.is_empty()).then(|| self.facts.iter().cloned().collect::<Vec<_>>().join(" "))
    }
}

/// The `$id` a failure to find a base names, as written, when the failure is at an `$id`
/// of one of `resources`, not at the reference.
fn relative_id(
    diagnostic: &Diagnostic,
    resources: impl IntoIterator<Item = ResourceHandle>,
) -> Option<String> {
    let location = diagnostic.location()?;
    if !location.pointer.ends_with("/$id") {
        return None;
    }
    let source = diagnostic.source_context()?.id;
    let root = resources
        .into_iter()
        .map(|resource| resource.root())
        .find(|root| root.source_context().id == source)?;
    root.pointer(&location.pointer)
        .ok()?
        .as_str()
        .map(str::to_owned)
}

/// A URI without its userinfo, which may hold a credential and which a reference that
/// resolves never carries (OA31-020).
fn without_userinfo(uri: &str) -> String {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return uri.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => uri.to_owned(),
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
                self.needs
                    .note(&diagnostic, reference.as_ref(), self.document.resources());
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
                            let written = edge.authored();
                            self.needs
                                .note(&diagnostic, Some(&written), self.document.resources());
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
        assert_eq!(without_userinfo("urn:example:a"), "urn:example:a");
    }
}
