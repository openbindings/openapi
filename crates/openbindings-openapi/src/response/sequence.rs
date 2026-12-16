//! Complete JSON-based sequences, never incremental delivery. Keep the received
//! frames until the parsed array has been checked against every original token.
use super::{JsonLimits, JsonValue, Limits, MediaType, Unread};

fn invalid() -> Unread {
    // A location within our temporary array is not a location on the wire.
    Unread::MalformedJson(
        "the complete JSON sequence has an invalid or incomplete record (OA32-021)".into(),
        None,
    )
}

#[derive(Clone, Copy)]
enum Framing {
    JsonLines,
    Ndjson,
    RecordSeparator,
}

fn whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

impl Framing {
    fn tokens(self, content: &[u8]) -> impl Iterator<Item = Result<&[u8], Unread>> {
        let rs = matches!(self, Self::RecordSeparator);
        let delimiter = if rs { 0x1e } else { b'\n' };
        content
            .split(move |&b| b == delimiter)
            // Runs of RS are not records (RFC 7464 section 2.1).
            .filter(move |part| !rs || !part.is_empty())
            .map(move |part| {
                if matches!(self, Self::Ndjson)
                    && part.strip_suffix(b"\r").unwrap_or(part).contains(&b'\r')
                {
                    return Err(invalid());
                }
                let mut token = part;
                while token.first().is_some_and(|&b| whitespace(b)) {
                    token = &token[1..];
                }
                while token.last().is_some_and(|&b| whitespace(b)) {
                    token = &token[..token.len() - 1];
                }
                let Some(first) = token.first() else {
                    return Err(invalid());
                };
                // RFC 7464 section 2.4. Non-self-delimited tokens need a
                // trailing whitespace octet to rule out truncation.
                if rs && !matches!(first, b'{' | b'[' | b'"') && !whitespace(*part.last().unwrap())
                {
                    return Err(invalid());
                }
                Ok(token)
            })
    }
}

pub(super) fn read(
    media: &MediaType,
    content: &[u8],
    limits: &Limits,
) -> Result<JsonValue, Unread> {
    if content.len() > limits.body_bytes {
        return Err(Unread::Bound("limits.body_bytes", limits.body_bytes));
    }
    let (mode, payload) = if crate::media::json_sequence(media) {
        if !content.is_empty() && (!content.starts_with(&[0x1e]) || content.ends_with(&[0x1e])) {
            return Err(invalid());
        }
        (Framing::RecordSeparator, content)
    } else if media.essence() == "application/x-ndjson" {
        (
            Framing::Ndjson,
            if content.is_empty() {
                content
            } else {
                content.strip_suffix(b"\n").ok_or_else(invalid)?
            },
        )
    } else {
        (
            Framing::JsonLines,
            content.strip_suffix(b"\n").unwrap_or(content),
        )
    };
    // Replacing separators with commas adds at most the two brackets.
    // Only the received bytes count against the transport's body limit.
    let mut aggregate = limits.clone();
    aggregate.body_bytes = limits.body_bytes.saturating_add(2);
    let max = JsonLimits::default().max_bytes;
    let mut array = Vec::with_capacity(content.len().saturating_add(2).min(max));
    array.push(b'[');
    if !content.is_empty() {
        for (i, token) in mode.tokens(payload).enumerate() {
            let token = token?;
            if i.saturating_add(1) >= limits.nodes {
                return Err(Unread::ValueLimit(limits.nodes));
            }
            if array
                .len()
                .saturating_add(token.len())
                .saturating_add(1 + usize::from(i > 0))
                > max
            {
                return Err(Unread::Bound("JsonLimits.max_bytes", max));
            }
            if i > 0 {
                array.push(b',');
            }
            array.extend_from_slice(token);
        }
    }
    array.push(b']');
    // Check boundaries before duplicate-name normalization. A comma within a
    // record or a container split across records can otherwise forge a valid
    // aggregate. Comparing only the number of records would be insufficient.
    super::checked_json(&array, &aggregate, |value| {
        let mut items = value.view().elements().ok_or_else(invalid)?;
        if !content.is_empty() {
            for token in mode.tokens(payload) {
                if items.next().ok_or_else(invalid)?.text().as_bytes() != token? {
                    return Err(invalid());
                }
            }
        }
        if items.next().is_some() {
            return Err(invalid());
        }
        Ok(())
    })
    .map_err(|e| match e {
        Unread::MalformedJson(..) => invalid(),
        e => e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read_as(media: &str, bytes: &[u8], limits: &Limits) -> Result<String, Unread> {
        read(&MediaType::parse(media).unwrap(), bytes, limits).map(|v| v.text().to_owned())
    }
    #[test]
    fn records_are_whole_json_texts() {
        for (media, bytes, expected) in [
            (
                "application/jsonl",
                "1\nnull\r\n [false] ",
                "[1,null,[false]]",
            ),
            ("application/x-ndjson", " \"a\"\r\ntrue\n", r#"["a",true]"#),
            (
                "application/json-seq",
                "\x1e\x1e{\n \"a\": 1, \"a\": 2}\x1e12345678901234567890\t",
                r#"[{"a":2},12345678901234567890]"#,
            ),
            ("application/geo+json-seq", "\x1e[]\x1e\"x\"", r#"[[],"x"]"#),
            ("application/json-seq", "", "[]"),
            ("application/jsonl", "", "[]"),
            ("application/x-ndjson", "", "[]"),
        ] {
            assert_eq!(
                read_as(media, bytes.as_bytes(), &Limits::default()).unwrap(),
                expected
            );
        }
        for (media, bad) in [
            (
                "application/jsonl",
                &[
                    "\n",
                    "1\n\n",
                    "[1\n2]",
                    "1,2\n[3\n4]",
                    "\u{feff}1",
                    "1\n{",
                    r#""\uDC00""#,
                ][..],
            ),
            (
                "application/x-ndjson",
                &["1", "\n", "1\n2", "\r1\n", "[1\n2]\n", "1\r\r\n"],
            ),
            (
                "application/json-seq",
                &[
                    "1\n",
                    "\x1e",
                    "\x1e1",
                    "\x1enull",
                    "\x1etrue",
                    "\x1e1\n\x1e",
                    "\x1e\n",
                    "\x1e1,2\n",
                    "\x1e1\n\x1e{",
                ],
            ),
        ] {
            for value in bad {
                assert!(
                    matches!(
                        read_as(media, value.as_bytes(), &Limits::default()),
                        Err(Unread::MalformedJson(_, None))
                    ),
                    "{media} {value:?}"
                );
            }
        }
        assert!(read_as("application/jsonl", b"\"\xff\"", &Limits::default()).is_err());
    }
    #[test]
    fn sequence_limits_cover_the_complete_array() {
        let mut limits = Limits {
            body_bytes: 3,
            nodes: 3,
            ..Limits::default()
        };
        assert_eq!(
            read_as("application/jsonl", b"1\n2", &limits).unwrap(),
            "[1,2]"
        );
        let empty = Limits {
            body_bytes: 0,
            nodes: 1,
            ..Limits::default()
        };
        for media in [
            "application/json-seq",
            "application/jsonl",
            "application/x-ndjson",
        ] {
            assert_eq!(read_as(media, b"", &empty).unwrap(), "[]");
            assert!(matches!(
                read_as(media, b"0", &empty),
                Err(Unread::Bound("limits.body_bytes", 0))
            ));
        }
        limits.nodes = 2;
        assert!(matches!(
            read_as("application/jsonl", b"1\n2", &limits),
            Err(Unread::ValueLimit(2))
        ));
        limits.nodes = 3;
        assert!(matches!(
            read_as("application/jsonl", b"1\n2\n", &limits),
            Err(Unread::Bound("limits.body_bytes", 3))
        ));
        limits.depth = 1;
        assert!(matches!(
            read_as("application/jsonl", b"[]", &limits),
            Err(Unread::Bound("limits.depth", 1))
        ));
    }
}
