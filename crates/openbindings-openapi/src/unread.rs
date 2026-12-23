//! Places in a description where an operation could be that pull does not read.
//!
//! The kinds ignore a field OpenAPI does not define (OA31-023), so such an entry is no fault
//! and nothing is refused for it. It can still hold a declaration its author meant as an
//! operation, so pull calls nothing gone while there is one.
use crate::{Kind, Message, Remedy, binding::METHODS, request::pointer_token};
use dynamic_openapi_client::{
    Document,
    exact::{Value, ValueKind},
    graph::ReferenceKind,
};

/// The Path Item fields that hold no operation, in any edition.
const PLAIN: [&str; 5] = ["$ref", "summary", "description", "servers", "parameters"];
const ADDITIONAL: &str = "additionalOperations";

/// The places found: the first few in words, and where the first is.
#[derive(Default)]
pub(crate) struct Unread {
    shown: Vec<Message>,
    count: usize,
    first: Option<String>,
}

impl Unread {
    pub fn none(&self) -> bool {
        self.count == 0
    }

    /// What was not read, to follow a sentence that says why it matters.
    pub fn sentence(&self) -> Message {
        let mut said = Message::join(self.shown.iter().cloned(), " ");
        if self.count > self.shown.len() {
            said.push(&message!(
                " There are {} more such places.",
                self.count - self.shown.len()
            ));
        }
        said
    }

    pub fn remedy(&self) -> Option<Remedy> {
        self.first
            .as_ref()
            .map(|pointer| Remedy::description(pointer.clone()))
    }

    fn note(&mut self, pointer: String, message: Message) {
        const SHOWN: usize = 3;
        self.count += 1;
        if self.shown.len() < SHOWN {
            self.shown.push(message);
        }
        self.first.get_or_insert(pointer);
    }

    /// The description's `paths` as a whole. A description may leave it out, which says
    /// nothing of an operation a binding already names, so that counts only when `bound`.
    pub fn paths(&mut self, paths: Option<&Value>, bound: bool) {
        match paths {
            None if bound => self.note(
                "/paths".into(),
                "The description has no \"paths\", which does not show that the operations \
                 of existing bindings were removed. If they were, write \"paths\": {}."
                    .into(),
            ),
            Some(paths) if paths.kind() != ValueKind::Object => {
                self.note("/paths".into(), "\"paths\" is not an object.".into());
            }
            _ => {}
        }
    }

    /// What the root of the description holds beside `paths` that is named like a path, as
    /// one indent too few in YAML leaves it.
    pub fn root(&mut self, root: &Value) {
        for (name, _) in root.members().into_iter().flatten() {
            if name.starts_with('/') {
                let message = message!(
                    "The description holds {:?} beside \"paths\". A path belongs under \"paths\".",
                    name
                );
                self.note(format!("/{}", pointer_token(name)), message);
            }
        }
    }

    /// An entry of `paths` whose key is no path.
    pub fn key(&mut self, key: &str) {
        if key.starts_with("x-") {
            return;
        }
        let message: Message = if key == "$ref" {
            "\"paths\" holds a \"$ref\", which OpenAPI does not follow there. Write the paths \
             themselves, or give each path its own \"$ref\"."
                .into()
        } else {
            message!(
                "The key {:?} under \"paths\" does not start with \"/\", so it is not a path.",
                key
            )
        };
        self.note(format!("/paths/{}", pointer_token(key)), message);
    }

    /// What the Path Item of `path`, and any its `$ref` leads to, holds beside operations.
    /// The caller has reported a reference that is malformed or names a missing file.
    pub fn path_item(&mut self, document: &Document, kind: Kind, path: &str, item: &Value) {
        let pointer = format!("/paths/{}", pointer_token(path));
        if item.kind() != ValueKind::Object {
            let message = message!("The path {:?} does not hold an object.", path);
            return self.note(pointer, message);
        }
        let reference = format!("{pointer}/$ref");
        let chain = if item.get("$ref").is_none() {
            vec![item.clone()]
        } else {
            let resolved = document
                .protocol_at(&pointer, ReferenceKind::PathItem)
                .and_then(|site| document.resolve_protocol(&site));
            let Ok(resolved) = resolved else {
                let message =
                    message!("The \"$ref\" of the path {:?} leads to no path item.", path);
                return self.note(reference, message);
            };
            resolved.chain.to_vec()
        };
        let before = self.count;
        let (mut operations, mut fields) = (false, false);
        for (depth, part) in chain.iter().enumerate() {
            let members: Vec<_> = part
                .members()
                .into_iter()
                .flatten()
                .filter(|(name, _)| !name.starts_with("x-"))
                .collect();
            let declares = members.iter().any(|(name, _)| holds(kind, name));
            operations |= declares;
            for (name, value) in &members {
                fields |= *name != "$ref";
                let object = value.kind() == ValueKind::Object;
                let lower = name.to_ascii_lowercase();
                let message = if PLAIN.contains(name) || holds(kind, name) && object {
                    continue;
                } else if holds(kind, name) {
                    message!(
                        "In the path {:?}, {:?} does not hold an object.",
                        path,
                        name
                    )
                } else if lower != *name && holds(kind, &lower) {
                    message!(
                        "The path {:?} holds {:?}. OpenAPI writes that method {:?}.",
                        path,
                        name,
                        lower
                    )
                } else if object || !declares {
                    message!(
                        "The path {:?} holds {:?}, which this OpenAPI version does not define there.",
                        path,
                        name
                    )
                } else {
                    // Text or a list beside the item's operations is no operation.
                    continue;
                };
                let at = if depth == 0 {
                    format!("{pointer}/{}", pointer_token(name))
                } else {
                    reference.clone()
                };
                self.note(at, message);
            }
        }
        // OpenAPI allows a Path Item without operations. The target is one when it holds what
        // only a Path Item does, or is where the description keeps them.
        let path_item = chain.last().is_some_and(|target| {
            let at = target.location().pointer;
            at.starts_with("/components/pathItems/")
                || ["parameters", "servers"]
                    .iter()
                    .any(|f| target.get(f).is_some())
        });
        if chain.len() > 1 && fields && !operations && !path_item && self.count == before {
            let message = message!(
                "The \"$ref\" of the path {:?} leads to an object that declares no operation.",
                path
            );
            self.note(reference, message);
        }
    }
}

/// Whether the edition gives operations to the Path Item field `name`.
fn holds(kind: Kind, name: &str) -> bool {
    match name {
        "trace" => kind != Kind::Swagger20,
        "query" | ADDITIONAL => kind == Kind::OpenApi32,
        name => METHODS.contains(&name),
    }
}
