//! The kind's check of YAML key spelling, before the client reads keys as text.
use crate::Message;
use crate::{Error, ErrorKind, check};
use dynamic_openapi_client::Limits;
use granit_parser::{Event, Parser, ScalarStyle};
use openbindings::WorkControl;
use std::{collections::HashMap, sync::Arc};

/// Check for a plain, untagged `<<` mapping key in original description bytes (OA31-012
/// and OA30-008). A host importing a description calls this before converting YAML to
/// JSON, which discards the spelling of keys. This check works on JSON too. The client
/// still owns syntax, duplicate keys and the other admission checks.
pub fn check_description_yaml(bytes: &[u8], limits: &Limits) -> Result<(), Error> {
    check_keys(bytes, limits, &openbindings::NeverCancelled)
}

enum Collection {
    Mapping(Option<Arc<str>>),
    Sequence(usize),
}

pub(crate) fn check_keys(
    bytes: &[u8],
    limits: &Limits,
    control: &dyn WorkControl,
) -> Result<(), Error> {
    check(control)?;
    if bytes.len() > limits.document_bytes {
        return Err(Error::limited(
            "document-limit",
            "limits.document_bytes",
            "description in bytes",
            limits.document_bytes,
            bytes.len(),
        ));
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(());
    };
    if !text.contains("<<") {
        return Ok(());
    }
    let options = granit_parser::options! {
        emit_comments: false,
        flow_nesting_limit: limits.depth,
        block_nesting_limit: limits.depth,
    };
    let mut collections = Vec::new();
    let mut path: Vec<Arc<str>> = Vec::new();
    let mut anchors = HashMap::new();
    let mut nodes = 0;
    let mut merges = 0;
    let mut first = None;
    for parsed in Parser::new_from_str_with_options(text, options) {
        check(control)?;
        let Ok((event, span)) = parsed else {
            break;
        };
        match &event {
            Event::MappingEnd | Event::SequenceEnd => {
                collections.pop();
                path.pop();
                continue;
            }
            Event::DocumentEnd => break,
            Event::SequenceStart(..)
            | Event::MappingStart(..)
            | Event::Scalar(..)
            | Event::Alias(..) => {}
            _ => continue,
        }
        nodes += 1;
        if nodes > limits.nodes {
            return Err(Error::limited(
                "document-limit",
                "limits.nodes",
                "description in nodes",
                limits.nodes,
                nodes,
            ));
        }
        if let Event::Scalar(value, _, anchor, _) = &event
            && *anchor != 0
        {
            anchors.insert(*anchor, Arc::<str>::from(value.as_ref()));
        }
        let segment = match collections.last_mut() {
            Some(Collection::Mapping(key)) if key.is_none() => {
                *key = match &event {
                    Event::Scalar(value, style, _, tag) => {
                        if value == "<<"
                            && *style == ScalarStyle::Plain
                            && tag.is_none()
                            && span.tag_start().is_none()
                        {
                            merges += 1;
                            if first.is_none() {
                                let mut pointer = String::new();
                                for segment in &path {
                                    if pointer.len().saturating_add(segment.len())
                                        > limits.document_bytes
                                    {
                                        return Err(Error::limited(
                                            "document-limit",
                                            "limits.document_bytes",
                                            "description path in bytes",
                                            limits.document_bytes,
                                            pointer.len().saturating_add(segment.len()),
                                        ));
                                    }
                                    pointer.push('/');
                                    pointer
                                        .push_str(&segment.replace('~', "~0").replace('/', "~1"));
                                }
                                pointer.push_str("/<<");
                                first = Some((span.start.line(), pointer));
                            }
                        }
                        Some(Arc::from(value.as_ref()))
                    }
                    Event::Alias(anchor) => anchors.get(anchor).cloned(),
                    _ => None,
                };
                if key.is_none() {
                    // The client handles alias resolution failures and non-scalar keys.
                    break;
                }
                continue;
            }
            Some(Collection::Mapping(key)) => key.take(),
            Some(Collection::Sequence(index)) => {
                let segment = Arc::from(index.to_string());
                *index += 1;
                Some(segment)
            }
            None => None,
        };
        let collection = match event {
            Event::MappingStart(..) => Collection::Mapping(None),
            Event::SequenceStart(..) => Collection::Sequence(0),
            _ => continue,
        };
        if let Some(segment) = segment {
            path.push(segment);
        }
        collections.push(collection);
    }
    if let Some((line, pointer)) = first {
        let keys = if merges == 1 {
            "a plain, untagged YAML key \"<<\"".into()
        } else {
            Message::default()
                .value(merges)
                .fixed(" plain, untagged YAML keys \"<<\", the first")
        };
        return Err(Error {
            message: Some(
                Message::from("The description has ")
                    .part(&keys)
                    .fixed(" at line ")
                    .value(line)
                    .fixed(", path ")
                    .value(crate::stop::quoted(&pointer))
                    .fixed(concat!(
                        " (OA31-012, OA30-008). Expand the merge or quote the ",
                        "literal key as \"<<\".",
                    )),
            ),
            ..Error::new(
                ErrorKind::InvalidInput,
                "yaml-merge-key",
                crate::Remedy::description(pointer.clone()).stated(),
            )
        });
    }
    Ok(())
}
