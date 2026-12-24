//! JSON-based sequences. `read` takes a complete sequence and keeps the received
//! frames until the parsed array has been checked against every original token.
//! `Records` delivers one record at a time and keeps only the record being received.
use super::{InvocationError, JsonLimits, JsonValue, Limits, MediaType, Unread};

fn invalid() -> Unread {
    invalid_under("(OA32-021)")
}

/// An invalid or incomplete record, under the rule that says so.
fn invalid_under(rule: &'static str) -> Unread {
    // A location within our temporary array is not a location on the wire.
    Unread::MalformedJson(
        crate::Message::from("the complete JSON sequence has an invalid or incomplete record ")
            .fixed(rule),
        None,
    )
}

/// An error from checking a temporary array, with any malformed JSON as `invalid`.
fn unlocated(error: Unread) -> Unread {
    match error {
        Unread::MalformedJson(..) => invalid(),
        error => error,
    }
}

/// An error already returned, to return again.
fn again(error: &Unread, rule: &'static str) -> Unread {
    match *error {
        Unread::MalformedJson(..) => invalid_under(rule),
        Unread::Bound(limit, maximum) => Unread::Bound(limit, maximum),
        Unread::ValueLimit(maximum) => Unread::ValueLimit(maximum),
        _ => InvocationError::execution_failed().into(),
    }
}

/// The limits of `read`'s array. Replacing separators with commas adds at most the two
/// brackets. Only the received bytes count against the transport's body limit.
fn aggregate(limits: &Limits) -> Limits {
    Limits {
        body_bytes: limits.body_bytes.saturating_add(2),
        ..limits.clone()
    }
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
    fn of(media: &MediaType) -> Self {
        if crate::media::json_sequence(media) {
            Self::RecordSeparator
        } else if media.essence() == "application/x-ndjson" {
            Self::Ndjson
        } else {
            Self::JsonLines
        }
    }

    /// Whether a token from `first` through `last`, its trailing whitespace included, is
    /// known to be complete. RFC 7464 section 2.4: in a JSON text sequence, a token that is
    /// not self-delimited needs a trailing whitespace octet to rule out truncation.
    fn complete(self, first: u8, last: u8) -> bool {
        !matches!(self, Self::RecordSeparator)
            || matches!(first, b'{' | b'[' | b'"')
            || whitespace(last)
    }

    fn tokens(self, content: &[u8]) -> impl Iterator<Item = Result<&[u8], Unread>> {
        let rs = matches!(self, Self::RecordSeparator);
        let delimiter = if rs { 0x1e } else { b'\n' };
        content
            .split(move |&b| b == delimiter)
            // Runs of RS are not records (RFC 7464 section 2.1), nor are the empty lines of
            // NDJSON (NDJSON section 3.2, OA32-021).
            .filter(move |&part| match self {
                Self::RecordSeparator => !part.is_empty(),
                Self::Ndjson => !matches!(part, b"" | b"\r"),
                Self::JsonLines => true,
            })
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
                match (token.first(), part.last()) {
                    (Some(&first), Some(&last)) if self.complete(first, last) => Ok(token),
                    _ => Err(invalid()),
                }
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
    let mode = Framing::of(media);
    let payload = match mode {
        Framing::RecordSeparator => {
            if !content.is_empty() && (!content.starts_with(&[0x1e]) || content.ends_with(&[0x1e]))
            {
                return Err(invalid());
            }
            content
        }
        Framing::Ndjson if content.is_empty() => content,
        Framing::Ndjson => content.strip_suffix(b"\n").ok_or_else(invalid)?,
        Framing::JsonLines => content.strip_suffix(b"\n").unwrap_or(content),
    };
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
    super::checked_json(&array, &aggregate(limits), |value, _| {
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
    .map_err(unlocated)
}

/// Incremental delivery of a JSON-based sequence (OA31-138, OA32-021, OA32-034). Each record is its
/// own value as soon as its end is received, and is checked as `read` checks it: the same
/// framing, the same JSON validation, exact numbers and last-occurrence member names. Only
/// the record being received is kept, within the room `read` would leave for it.
///
/// - `push` returns the record its octet ends: a line feed in JSON Lines and NDJSON, the
///   next RS of an RFC 7464 sequence. `finish` returns a last record without one. An empty
///   sequence delivers nothing, and a final line feed or an empty NDJSON line adds no record.
/// - `read`'s array still bounds the sequence as a whole: received octets count against
///   `limits.body_bytes`, values against `limits.nodes` (the array counting one, even for
///   an empty sequence), and the array's length against `JsonLimits::max_bytes`. Depth
///   applies to each record alone. Pass the same limits to every call.
/// - Records delivered before an error stay delivered. The error ends the sequence, and
///   every later call returns it again. The first fault in wire order is reported, so with
///   several faults the error can differ from `read`'s, which checks the framing and bounds
///   of every record before any JSON.
pub(crate) struct Records {
    mode: Framing,
    /// The rule of the source's kind that an unreadable record breaks.
    rule: &'static str,
    /// `JsonLimits::max_bytes`, the bound of `read`'s array.
    max: usize,
    /// Octets received, counted against `limits.body_bytes`.
    received: usize,
    /// The last octet received.
    last: Option<u8>,
    delivered: usize,
    /// The length `read`'s array would have so far, its `[` included.
    array: usize,
    /// The values `read`'s array would hold so far, itself included.
    values: usize,
    /// The current record's token as received, without leading whitespace.
    buffer: Vec<u8>,
    part: Part,
    state: State,
}

/// The octets received since the last delimiter.
#[derive(Default)]
struct Part {
    started: bool,
    /// The first octet that is not whitespace.
    first: Option<u8>,
    last: u8,
    /// The length of `buffer` through the last octet that is not whitespace.
    end: usize,
    /// Octets beyond the room `read` leaves for this token were not kept.
    full: bool,
    /// The token itself exceeds that room.
    over: bool,
    /// NDJSON: the previous octet was a CR, which must end the line.
    cr: bool,
    /// The record cannot be read, whatever follows until it ends.
    broken: bool,
    /// The octets received, up to two.
    octets: u8,
}

enum State {
    Open,
    Finished,
    /// The error that ended the sequence, as `again` returns it.
    Failed(Unread),
}

impl Records {
    pub(crate) fn new(media: &MediaType, kind: crate::Kind) -> Self {
        Self {
            mode: Framing::of(media),
            rule: match kind {
                crate::Kind::OpenApi32 => "(OA32-021)",
                _ => "(OA31-138)",
            },
            max: JsonLimits::default().max_bytes,
            received: 0,
            last: None,
            delivered: 0,
            array: 1,
            values: 1,
            buffer: Vec::new(),
            part: Part::default(),
            state: State::Open,
        }
    }

    /// Receive the next octet: the record it ends, if any.
    pub(crate) fn push(&mut self, byte: u8, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        self.open()?;
        let result = self.receive(byte, limits);
        self.settle(result)
    }

    /// End the sequence: a last record no delimiter ended, if any.
    pub(crate) fn finish(&mut self, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        if matches!(self.state, State::Finished) {
            return Ok(None);
        }
        self.open()?;
        self.state = State::Finished;
        let result = self.end(limits);
        self.settle(result)
    }

    fn open(&self) -> Result<(), Unread> {
        match &self.state {
            State::Open => Ok(()),
            State::Failed(error) => Err(again(error, self.rule)),
            State::Finished => Err(InvocationError::execution_failed().into()),
        }
    }

    fn settle<T>(&mut self, result: Result<T, Unread>) -> Result<T, Unread> {
        result.map_err(|error| {
            self.state = State::Failed(again(&error, self.rule));
            match error {
                Unread::MalformedJson(..) => invalid_under(self.rule),
                error => error,
            }
        })
    }

    fn receive(&mut self, byte: u8, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        self.received = self.received.saturating_add(1);
        if self.received > limits.body_bytes {
            return Err(Unread::Bound("limits.body_bytes", limits.body_bytes));
        }
        let first = self.last.replace(byte).is_none();
        match self.mode {
            // Runs of RS are not records (RFC 7464 section 2.1).
            Framing::RecordSeparator if byte == 0x1e => {
                if self.part.started {
                    self.record(limits).map(Some)
                } else {
                    Ok(None)
                }
            }
            Framing::Ndjson if byte == b'\n' && self.part.octets == u8::from(self.part.cr) => {
                self.part = Part::default();
                Ok(None)
            }
            Framing::JsonLines | Framing::Ndjson if byte == b'\n' => self.record(limits).map(Some),
            mode => {
                // Octets before the first RS, or a CR that no LF follows, spoil the record.
                // It fails once it ends, and content cut off before then decides nothing.
                self.part.broken |= match mode {
                    Framing::RecordSeparator => first,
                    Framing::Ndjson => self.part.cr,
                    Framing::JsonLines => false,
                };
                self.part.cr = matches!(mode, Framing::Ndjson) && byte == b'\r';
                self.add(byte);
                Ok(None)
            }
        }
    }

    fn end(&mut self, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        let Some(last) = self.last else {
            // `read` still checks its empty array against the limits.
            return super::checked_json(b"[]", &aggregate(limits), |_, _| Ok(())).map(|_| None);
        };
        match (self.mode, last) {
            (Framing::RecordSeparator, 0x1e) => Err(invalid()),
            (Framing::RecordSeparator, _) => self.record(limits).map(Some),
            (_, b'\n') => Ok(None),
            (Framing::Ndjson, _) => Err(invalid()),
            (Framing::JsonLines, _) => self.record(limits).map(Some),
        }
    }

    fn add(&mut self, byte: u8) {
        let comma = usize::from(self.delivered > 0);
        let room = self
            .max
            .saturating_sub(self.array.saturating_add(1 + comma));
        let part = &mut self.part;
        part.started = true;
        part.octets = part.octets.saturating_add(1).min(2);
        part.last = byte;
        if part.broken {
            return;
        }
        let blank = whitespace(byte);
        if part.first.is_none() {
            if blank {
                return;
            }
            part.first = Some(byte);
        }
        if part.full || self.buffer.len() >= room {
            // Only trailing whitespace may lie beyond the room.
            part.full = true;
            part.over |= !blank;
        } else {
            self.buffer.push(byte);
            if !blank {
                part.end = self.buffer.len();
            }
        }
    }

    /// The record just ended, checked in `read`'s order: its framing, the record count, the
    /// array's length, then its JSON.
    fn record(&mut self, limits: &Limits) -> Result<JsonValue, Unread> {
        let part = std::mem::take(&mut self.part);
        let Some(first) = part.first else {
            return Err(invalid());
        };
        if part.broken || !self.mode.complete(first, part.last) {
            return Err(invalid());
        }
        if self.delivered.saturating_add(1) >= limits.nodes {
            return Err(Unread::ValueLimit(limits.nodes));
        }
        if part.over {
            return Err(Unread::Bound("JsonLimits.max_bytes", self.max));
        }
        self.buffer.truncate(part.end);
        let token = self.buffer.as_slice();
        let own = Limits {
            // The values left in `read`'s array.
            nodes: limits.nodes.saturating_sub(self.values),
            ..limits.clone()
        };
        let mut counted = 0;
        let checked = super::checked_json(token, &own, |value, count| {
            // A byte order mark is no part of a record, as it is none of `read`'s array.
            if value.text().as_bytes() != token {
                return Err(invalid());
            }
            // Counted before duplicate names are removed, as `read` counts them.
            counted = count;
            Ok(())
        });
        let length = token.len();
        self.buffer.clear();
        let value = checked.map_err(|e| match e {
            Unread::ValueLimit(_) => Unread::ValueLimit(limits.nodes),
            e => unlocated(e),
        })?;
        self.values += counted;
        self.array += length + usize::from(self.delivered > 0);
        self.delivered += 1;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read_as(media: &str, bytes: &[u8], limits: &Limits) -> Result<String, Unread> {
        read(&MediaType::parse(media).unwrap(), bytes, limits).map(|v| v.text().into_owned())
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
            ("application/x-ndjson", "\n1\r\n\r\n\n2\n\n", "[1,2]"),
            ("application/x-ndjson", "\n\r\n", "[]"),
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
                &[
                    "1", " \n", "1\n \r\n", "\n1", "\n\r", "1\n2", "\r1\n", "[1\n2]\n", "1\r\r\n",
                ],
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

    const MEDIA: [&str; 3] = [
        "application/json-seq",
        "application/jsonl",
        "application/x-ndjson",
    ];

    type Deliveries = (Vec<(usize, String)>, Result<(), (usize, Unread)>);

    /// Each delivered record with the index of the octet that ended it, the length for
    /// `finish`, and where an error came.
    fn deliveries(media: &str, bytes: &[u8], limits: &Limits) -> Deliveries {
        let mut records = Records::new(&MediaType::parse(media).unwrap(), crate::Kind::OpenApi32);
        let mut delivered = Vec::new();
        for (at, &byte) in bytes.iter().enumerate() {
            match records.push(byte, limits) {
                Ok(record) => delivered.extend(record.map(|r| (at, r.text().into_owned()))),
                Err(e) => return (delivered, Err((at, e))),
            }
        }
        let end = match records.finish(limits) {
            Ok(record) => {
                delivered.extend(record.map(|r| (bytes.len(), r.text().into_owned())));
                Ok(())
            }
            Err(e) => Err((bytes.len(), e)),
        };
        (delivered, end)
    }

    fn records_as(media: &str, bytes: &[u8], limits: &Limits) -> Result<String, Unread> {
        let (delivered, end) = deliveries(media, bytes, limits);
        end.map_err(|(_, e)| e)?;
        let items: Vec<_> = delivered.into_iter().map(|(_, r)| r).collect();
        Ok(format!("[{}]", items.join(",")))
    }

    /// The records' outcome, asserted equal to `read`'s.
    fn parity(media: &str, bytes: &[u8], limits: &Limits) -> Result<String, Unread> {
        let records = records_as(media, bytes, limits);
        assert_eq!(
            format!("{records:?}"),
            format!("{:?}", read_as(media, bytes, limits)),
            "{media} {:?}",
            String::from_utf8_lossy(bytes)
        );
        records
    }

    fn at(expected: &[(usize, &str)]) -> Vec<(usize, String)> {
        expected.iter().map(|&(i, r)| (i, r.to_owned())).collect()
    }

    #[test]
    fn records_match_complete_reads() {
        for (media, bytes) in [
            ("application/jsonl", &b"1\nnull\r\n [false] "[..]),
            ("application/x-ndjson", b" \"a\"\r\ntrue\n"),
            ("application/x-ndjson", b"1\r\n2\r\n"),
            (
                "application/json-seq",
                b"\x1e\x1e{\n \"a\": 1, \"a\": 2}\x1e12345678901234567890\t",
            ),
            ("application/geo+json-seq", b"\x1e[]\x1e\"x\""),
            (
                "application/json-seq",
                b"\x1e{\"a\":\n[1,\n2]}\n\x1e\x1e\x1e3\r\n",
            ),
            ("application/jsonl", b"\n"),
            ("application/jsonl", b"1\n\n"),
            ("application/jsonl", b"1\n \n"),
            ("application/jsonl", b"[1\n2]"),
            ("application/jsonl", b"1,2\n[3\n4]"),
            ("application/jsonl", b"\xEF\xBB\xBF1"),
            ("application/jsonl", b"1\n{"),
            ("application/jsonl", br#""\uDC00""#),
            ("application/jsonl", b"\"\xff\""),
            ("application/x-ndjson", b"1"),
            ("application/x-ndjson", b"\n"),
            ("application/x-ndjson", b"1\n2"),
            ("application/x-ndjson", b"\r1\n"),
            ("application/x-ndjson", b"[1\n2]\n"),
            ("application/x-ndjson", b"1\r\r\n"),
            ("application/x-ndjson", b"1\r2\n"),
            ("application/x-ndjson", b"\r\n"),
            ("application/x-ndjson", b"1\n\r\n"),
            ("application/x-ndjson", b"\n1\r\n\r\n\n2\n\n"),
            ("application/x-ndjson", b" \n"),
            ("application/x-ndjson", b"1\n \r\n2\n"),
            ("application/x-ndjson", b"\n\r"),
            ("application/x-ndjson", b"\r\r\n"),
            ("application/json-seq", b"1\n"),
            ("application/json-seq", b"\x1e"),
            ("application/json-seq", b"\x1e1"),
            ("application/json-seq", b"\x1enull"),
            ("application/json-seq", b"\x1etrue"),
            ("application/json-seq", b"\x1e1\n\x1e"),
            ("application/json-seq", b"\x1e\n"),
            ("application/json-seq", b"\x1e \x1e1\n"),
            ("application/json-seq", b"\x1e1,2\n"),
            ("application/json-seq", b"\x1e1\n\x1e{"),
        ] {
            // Valid and malformed cases alike; only the parity is asserted.
            let _ = parity(media, bytes, &Limits::default());
        }
        // Every sequence of up to four pieces, in every framing.
        const PIECES: [&str; 12] = [
            "\x1e",
            "\n",
            "\r",
            " ",
            "1",
            "null",
            "[",
            "]",
            ",",
            r#""\ud83d""#,
            r#"{"a":1,"a":[2]}"#,
            "123456789012345678901234567890",
        ];
        for media in MEDIA {
            for length in 0..=4 {
                for index in 0..PIECES.len().pow(length) {
                    let mut bytes = String::new();
                    let mut rest = index;
                    for _ in 0..length {
                        bytes.push_str(PIECES[rest % PIECES.len()]);
                        rest /= PIECES.len();
                    }
                    let _ = parity(media, bytes.as_bytes(), &Limits::default());
                }
            }
        }
    }

    #[test]
    fn records_arrive_with_their_last_octet() {
        let limits = Limits::default();
        for (media, bytes, expected) in [
            (
                "application/jsonl",
                &b"1\n22\nnull"[..],
                &[(1, "1"), (4, "22"), (9, "null")][..],
            ),
            ("application/x-ndjson", b"1\r\n2\n", &[(2, "1"), (4, "2")]),
            (
                "application/json-seq",
                b"\x1e1\n\x1e\x1e{\n}\x1e\"s\"",
                &[(3, "1"), (8, "{\n}"), (12, "\"s\"")],
            ),
            // A null record is a record. A final line feed adds none.
            ("application/jsonl", b"null", &[(4, "null")]),
            ("application/jsonl", b"null\n", &[(4, "null")]),
            ("application/x-ndjson", b"null\n", &[(4, "null")]),
            // An empty NDJSON line adds none either.
            (
                "application/x-ndjson",
                b"\n1\n\r\n\n2\r\n\n",
                &[(2, "1"), (8, "2")],
            ),
            ("application/x-ndjson", b"\n\r\n", &[]),
            ("application/json-seq", b"\x1enull\n", &[(6, "null")]),
            ("application/json-seq", b"\x1e\x1e\x1enull ", &[(8, "null")]),
        ] {
            let (delivered, end) = deliveries(media, bytes, &limits);
            assert!(end.is_ok(), "{media} {bytes:?}");
            assert_eq!(delivered, at(expected), "{media} {bytes:?}");
        }
        for media in MEDIA {
            let mut records =
                Records::new(&MediaType::parse(media).unwrap(), crate::Kind::OpenApi32);
            assert!(records.finish(&limits).unwrap().is_none());
            assert!(records.finish(&limits).unwrap().is_none());
            assert!(records.push(b'1', &limits).is_err());
        }
    }

    #[test]
    fn malformed_records_fail_where_they_end() {
        let limits = Limits::default();
        let mut long = "7\n".repeat(1000);
        long.push('[');
        for (media, bytes, delivered, failed) in [
            ("application/jsonl", "1\n2\n[3\n4]", 2, 6),
            // Containers and strings split across records.
            ("application/jsonl", "[1\n2]", 0, 2),
            ("application/jsonl", "\"a\nb\"", 0, 2),
            ("application/jsonl", "1\n{", 1, 3),
            ("application/jsonl", long.as_str(), 1000, 2001),
            ("application/x-ndjson", "1\n2\r3\n", 1, 5),
            ("application/x-ndjson", "1\n2", 1, 3),
            ("application/json-seq", "\x1e1\n\x1e1\x1e2\n", 1, 5),
            ("application/json-seq", "\x1e1\n\x1e", 1, 4),
            ("application/json-seq", "1\n", 0, 2),
            ("application/json-seq", "1\n\x1e2\n", 0, 2),
        ] {
            let (records, end) = deliveries(media, bytes.as_bytes(), &limits);
            assert_eq!(records.len(), delivered, "{media} {bytes:?}");
            assert!(
                matches!(end, Err((index, Unread::MalformedJson(_, None))) if index == failed),
                "{media} {bytes:?}"
            );
            assert!(
                matches!(
                    parity(media, bytes.as_bytes(), &limits),
                    Err(Unread::MalformedJson(_, None))
                ),
                "{media} {bytes:?}"
            );
        }
        // The error ends the sequence.
        let mut records = Records::new(
            &MediaType::parse("application/jsonl").unwrap(),
            crate::Kind::OpenApi32,
        );
        assert!(records.push(b'[', &limits).unwrap().is_none());
        let failed = format!("{:?}", records.push(b'\n', &limits).map(|_| ()));
        assert!(failed.starts_with("Err(MalformedJson("), "{failed}");
        assert_eq!(
            format!("{:?}", records.push(b'1', &limits).map(|_| ())),
            failed
        );
        assert_eq!(format!("{:?}", records.finish(&limits).map(|_| ())), failed);
    }

    #[test]
    fn records_keep_exact_numbers_and_last_member_names() {
        let limits = Limits::default();
        let numbers = [
            "12345678901234567890123456789012345678901234567890",
            "-0.0E+00",
            "0.10000000000000000000000000001",
            "-9223372036854775809",
            "18446744073709551616",
        ];
        for (media, stream) in [
            ("application/jsonl", numbers.join("\n")),
            ("application/x-ndjson", numbers.join("\r\n") + "\r\n"),
            (
                "application/json-seq",
                format!("\x1e{}\n", numbers.join("\n\x1e")),
            ),
        ] {
            let (delivered, end) = deliveries(media, stream.as_bytes(), &limits);
            assert!(end.is_ok());
            let records: Vec<_> = delivered.iter().map(|(_, r)| r.as_str()).collect();
            assert_eq!(records, numbers);
            assert_eq!(
                parity(media, stream.as_bytes(), &limits).unwrap(),
                format!("[{}]", numbers.join(","))
            );
        }
        let first = r#"{"a":1,"a":{"b":1,"b":2.50}}"#;
        let last = r#""é\n""#;
        let stream = format!("{first}\n{last}");
        let (delivered, end) = deliveries("application/jsonl", stream.as_bytes(), &limits);
        assert!(end.is_ok());
        assert_eq!(
            delivered,
            at(&[(first.len(), r#"{"a":{"b":2.50}}"#), (stream.len(), last)])
        );
        assert_eq!(
            parity("application/jsonl", stream.as_bytes(), &limits).unwrap(),
            format!(r#"[{{"a":{{"b":2.50}}}},{last}]"#)
        );
    }

    #[test]
    fn records_keep_aggregate_and_per_value_limits() {
        let limits = |body_bytes, nodes, depth| Limits {
            body_bytes,
            nodes,
            depth,
            ..Limits::default()
        };
        let exact = |media, bytes: &str, limits| parity(media, bytes.as_bytes(), &limits);
        // Values accumulate across records. Member names are not values.
        let jsonl = "application/jsonl";
        assert_eq!(
            exact(jsonl, "[1]\n2", limits(64, 4, 64)).unwrap(),
            "[[1],2]"
        );
        assert!(matches!(
            exact(jsonl, "[1]\n2", limits(64, 3, 64)),
            Err(Unread::ValueLimit(3))
        ));
        assert!(
            exact(
                jsonl,
                r#"{"a":1}
{"b":[]}"#,
                limits(64, 5, 64)
            )
            .is_ok()
        );
        assert!(matches!(
            exact(
                jsonl,
                r#"{"a":1}
{"b":[]}"#,
                limits(64, 4, 64)
            ),
            Err(Unread::ValueLimit(4))
        ));
        // Received octets accumulate across records. Depth applies to each record alone,
        // where `read` counts its array too.
        let ndjson = "application/x-ndjson";
        assert_eq!(exact(ndjson, "1\n2\n", limits(4, 64, 64)).unwrap(), "[1,2]");
        assert!(matches!(
            exact(ndjson, "1\n2\n", limits(3, 64, 64)),
            Err(Unread::Bound("limits.body_bytes", 3))
        ));
        let seq = "application/json-seq";
        let nested = b"\x1e[[1]]\x1e2\n";
        assert!(read_as(seq, nested, &limits(64, 64, 3)).is_ok());
        assert!(read_as(seq, nested, &limits(64, 64, 2)).is_err());
        assert!(records_as(seq, nested, &limits(64, 64, 2)).is_ok());
        assert!(matches!(
            records_as(seq, nested, &limits(64, 64, 1)),
            Err(Unread::Bound("limits.depth", 1))
        ));
        // An empty sequence delivers nothing yet is charged as `read` charges it.
        for media in MEDIA {
            assert_eq!(exact(media, "", limits(0, 1, 1)).unwrap(), "[]");
            assert!(matches!(
                exact(media, "", limits(0, 0, 1)),
                Err(Unread::ValueLimit(0))
            ));
            let _ = exact(media, "", limits(0, 1, 0));
        }
        // Every combination of small limits gives the same outcome, `read`'s array one level
        // deeper; with several limits exceeded, the one reported may differ.
        for (media, bytes) in [
            (seq, "\x1e[1,{\"a\":[]}]\x1e2\n\x1e\"x\""),
            (jsonl, "[1,{\"a\":[]}]\n2\n\"x\""),
            (ndjson, "[1,{\"a\":[]}]\n2\n\"x\"\n"),
        ] {
            for body_bytes in 0..=bytes.len() + 1 {
                for nodes in 0..=8 {
                    for depth in 0..=4 {
                        let whole = limits(body_bytes, nodes, depth + 1);
                        let whole = read_as(media, bytes.as_bytes(), &whole);
                        let limits = limits(body_bytes, nodes, depth);
                        let records = records_as(media, bytes.as_bytes(), &limits);
                        match (&whole, &records) {
                            (Ok(whole), Ok(records)) => assert_eq!(whole, records),
                            (
                                Err(Unread::Bound(..) | Unread::ValueLimit(_)),
                                Err(Unread::Bound(..) | Unread::ValueLimit(_)),
                            ) => {}
                            _ => panic!(
                                "{media} {body_bytes} {nodes} {depth}: {whole:?} {records:?}"
                            ),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn records_keep_the_bound_of_the_whole_array() {
        let max = JsonLimits::default().max_bytes;
        let limits = Limits {
            body_bytes: max.saturating_mul(2),
            ..Limits::default()
        };
        let string = |length: usize| format!("\"{}\"", "a".repeat(length - 2));
        // `[1,` and `]` leave max - 4 octets for the second record. Trailing whitespace
        // beyond them is not part of it.
        for (bytes, within) in [
            (format!("1\n{}", string(max - 4)), true),
            (format!("1\n{}    \n", string(max - 4)), true),
            (format!("1\n{}", string(max - 3)), false),
            (format!("1\n[{}]", " ".repeat(max)), false),
        ] {
            let records = parity("application/jsonl", bytes.as_bytes(), &limits);
            assert_eq!(records.is_ok(), within);
            if !within {
                assert!(
                    matches!(records, Err(Unread::Bound("JsonLimits.max_bytes", m)) if m == max)
                );
            }
        }
    }

    #[test]
    fn records_retain_one_record_at_a_time() {
        let limits = Limits {
            body_bytes: usize::MAX,
            nodes: usize::MAX,
            ..Limits::default()
        };
        let mut records = Records::new(
            &MediaType::parse("application/x-ndjson").unwrap(),
            crate::Kind::OpenApi32,
        );
        let count = (JsonLimits::default().max_bytes / 8).min(100_000);
        for _ in 0..count {
            for &byte in b"[12]\n" {
                records.push(byte, &limits).unwrap();
            }
        }
        assert!(records.finish(&limits).unwrap().is_none());
        assert_eq!(records.delivered, count);
        assert!(records.buffer.capacity() <= 16);
    }
}
