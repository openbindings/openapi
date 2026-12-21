//! Optional OpenAPI evidence in an ordinary Source Puller notice. A report
//! without this notice makes no statement about the presence of receivers.
use super::{J, Row, notice};
use crate::{
    Error, ErrorKind, Options, WorkControl, analysis, check,
    receivers::{self, Parent, Site},
};
use dynamic_openapi_client::diagnostics::Code;
use openbindings::JsonValue;
use openbindings_source_pull::{CancellationToken, PullNotice};

// Keep both the auxiliary walk and the emitted evidence small even on a host
// configured for large descriptions. Do not truncate interdependent arrays.
const CAP: usize = 1 << 20;

impl<T> crate::OpenApi<T> {
    /// Return a bounded observation for display alongside a checked pull.
    /// Pass the same kind and source data to reuse a prepared graph. Reads only
    /// supplied data. Does not call a puller or change its result or proposals.
    /// `bytes` limits the walk's retained rows and the encoded notice, each
    /// also capped at 1 MiB and by the adapter result limit.
    ///
    /// No notice means no evidence, including when discovery exceeds its
    /// budget or finds nothing. Version 1 details contain report-local links,
    /// a completeness flag and deferred reasons. They omit callback expression
    /// keys. Treat source labels as untrusted. Value contracts are unassessed.
    ///
    /// # Errors
    /// Reports cancellation and source preparation failures.
    pub fn receiver_notice(
        &self,
        kind: &str,
        data: &JsonValue,
        bytes: usize,
        control: &CancellationToken,
    ) -> Result<Option<PullNotice>, Error> {
        check(control)?;
        let room = bytes.min(self.options.result_bytes).min(CAP);
        if kind == crate::KIND_20 || room == 0 {
            return Ok(None);
        }
        let (cancel, _relay) = crate::relay(control);
        let graph = self.receiver_graph(kind, data, &cancel)?;
        let note = inventory(&graph, &self.options, control, room)?;
        check(control)?;
        Ok(note)
    }
}

fn inventory(
    graph: &analysis::SourceGraph,
    options: &Options,
    control: &dyn WorkControl,
    budget: usize,
) -> Result<Option<PullNotice>, Error> {
    let inv = match receivers::inventory(graph, options, control, budget) {
        Ok(inv) => inv,
        Err(e) if e.kind() == ErrorKind::Limit => return Ok(None),
        Err(e) => return Err(e),
    };
    if inv.declarations.is_empty() && inv.deferred.is_empty() {
        return Ok(None);
    }
    let complete = inv.deferred.is_empty();
    let message = if complete {
        format!(
            "Receiver discovery found {} declarations and {} methods. Value contracts are unassessed.",
            inv.declarations.len(),
            inv.methods.len()
        )
    } else {
        "Receiver discovery is partial. Value contracts are unassessed.".to_owned()
    };
    // All links refer only to the two arrays in this snapshot. The value of
    // an expression is itself a map key and recurs in every descendant pointer.
    // Never forward a child pointer, reference text, or a raw client diagnostic.
    let mut declarations = Vec::new();
    // Parent identities are local to this reading. The path label can be
    // withheld even when two paths mount the same referenced Path Item.
    let mut parents = std::collections::BTreeMap::new();
    for declaration in &inv.declarations {
        check(control)?;
        let mut entry = Row::from([
            (
                "role",
                J::str(if declaration.parent.is_some() {
                    "callback"
                } else {
                    "webhook"
                }),
            ),
            ("resource", index(declaration.site.resource)),
        ]);
        if safe_name(&declaration.name) {
            entry.insert("name", J::str(&declaration.name));
        }
        match &declaration.parent {
            None => public_pointer(&mut entry, &declaration.site),
            Some(Parent::Receiver(parent)) => {
                entry.insert("parentMethod", index(*parent));
            }
            Some(Parent::Path { path, method, .. }) => {
                let next = parents.len();
                let id = *parents.entry((path, method)).or_insert(next);
                let mut parent = Row::from([("method", J::str(method)), ("id", index(id))]);
                if path
                    .bytes()
                    .all(|b| safe_char(b) || matches!(b, b'/' | b'{' | b'}'))
                {
                    parent.insert("path", J::str(path));
                }
                entry.insert("parent", J::from(parent));
                public_pointer(&mut entry, &declaration.site);
            }
        }
        declarations.push(J::from(entry));
    }
    let mut methods = Vec::new();
    for method in inv.methods {
        check(control)?;
        let mut entry = Row::from([
            ("declaration", index(method.declaration)),
            ("method", J::Str(method.method)),
            ("resource", index(method.site.resource)),
        ]);
        if method.expression.is_none() {
            public_pointer(&mut entry, &method.site);
        }
        methods.push(J::from(entry));
    }
    let mut deferred = Vec::new();
    for issue in inv.deferred {
        check(control)?;
        let mut entry = Row::from([
            ("resource", index(issue.site.resource)),
            ("reason", J::str(reason(issue.code))),
        ]);
        if let Some(id) = issue.declaration {
            entry.insert("declaration", index(id));
        }
        deferred.push(J::from(entry));
    }
    let details = Row::from([
        ("version", index(1)),
        ("complete", J::Bool(complete)),
        ("valueContracts", J::str("unassessed")),
        ("declarations", J::Arr(declarations)),
        ("methods", J::Arr(methods)),
        ("deferred", J::Arr(deferred)),
    ]);
    let note = J::from(notice(
        "code",
        "receiver-inventory",
        &message,
        None,
        details,
    ))
    .text();
    check(control)?;
    if note.len() > budget {
        return Ok(None);
    }
    Ok(JsonValue::parse_owned_with_limits(
        note.into_bytes(),
        options.document_json_limits.unwrap_or_default(),
    )
    .ok()
    .and_then(|v| PullNotice::from_json(v).ok()))
}

fn index(n: usize) -> J {
    J::Raw(n.to_string())
}
fn safe_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
}
fn safe_name(name: &str) -> bool {
    name.bytes().all(safe_char)
}

// Only known top-level positions can be echoed. An arbitrary referenced target
// or failure pointer may itself lie under a callback expression elsewhere.
fn public_pointer(entry: &mut Row, site: &Site) {
    if site.resource != 0 {
        return;
    }
    let mut tokens = site.pointer.split('/').skip(1);
    let safe = match tokens.next() {
        Some("webhooks") => {
            tokens.next().is_some_and(safe_name)
                && tokens.next().is_none_or(safe_name)
                && tokens.next().is_none()
        }
        Some("paths") => {
            tokens.next().is_some_and(|s| {
                s.bytes()
                    .all(|b| safe_char(b) || matches!(b, b'~' | b'{' | b'}'))
            }) && tokens.next().is_some_and(safe_name)
                && tokens.next() == Some("callbacks")
                && tokens.next().is_some_and(safe_name)
                && tokens.next().is_none()
        }
        _ => false,
    };
    if safe {
        entry.insert("pointer", J::str(&site.pointer));
    }
}

fn reason(code: Code) -> &'static str {
    match code {
        Code::ReferenceCycle => "cycle",
        Code::MissingResourceBase => "missingBase",
        Code::ResourceUnavailable | Code::ExternalReference => "missingResource",
        Code::MissingReference => "missingTarget",
        Code::InvalidReference | Code::InvalidPointer => "invalidReference",
        Code::AmbiguousReference => "conflict",
        Code::WrongReferenceKind => "unknownRole",
        Code::Limit => "limit",
        Code::InvalidDeclaration => "invalidDeclaration",
        _ => "unresolved",
    }
}
