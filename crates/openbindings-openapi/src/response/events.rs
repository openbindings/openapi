//! Server-sent events, read as the 3.2 kind reads a final 2xx `text/event-stream` with
//! content (WHATWG HTML, "Server-sent events"; OAS 3.2, "Special Considerations for
//! Server-Sent Events"). `Events` delivers each dispatched event as its own value, an event
//! object, as soon as the blank line that dispatches it is received, and keeps only the
//! event being received. `read` gives the content of a non-2xx as one array of its events.
//!
//! - The stream is UTF-8, each invalid sequence replaced by U+FFFD, and one leading byte
//!   order mark is not part of it. `Content-Type` parameters change nothing.
//! - A line ends at CR, LF or CRLF, a CRLF split across chunks included. A line starting
//!   with `:` is a comment. A field's value follows its first `:`, less one leading U+0020;
//!   a line without `:` is a field with an empty value. Field names compare exactly, and
//!   fields other than `data`, `event`, `id` and `retry` are ignored.
//! - A blank line dispatches the block's event when the block has a `data` line. Its `data`
//!   lines are joined with LF and stay a string, even when they hold JSON. An empty `data`
//!   line dispatches the empty string. A block without one dispatches nothing.
//! - The event object holds `data`, then `event`, `id` and `retry` only when its own block
//!   supplied a valid one, the last of each: an `id` holding NUL is ignored, and a `retry`
//!   is ASCII digits only, written as the exact integer they denote, so `007` is `7`.
//! - Nothing is implied, unlike an `EventSource`: no `message` type, no last event ID
//!   carried to a later event, no reconnection and no replay. An event the content ends
//!   before its blank line is discarded.
//! - Every limit applies to each event alone, since no array holds them all: what its block
//!   keeps, and the octets of each line, against `limits.body_bytes`, and its object against
//!   `limits.nodes`, `limits.depth` and `JsonLimits::max_bytes`. A block is bounded as it
//!   is received, whether or not it dispatches. Comments and ignored fields keep nothing, so
//!   any number of them may pass, each a line within the bound. The caller counts the stream
//!   as a whole. Events delivered before an error stay delivered. The error ends the stream,
//!   and every later call returns it again.
//! - Content that ends early, offered while received or retained, delivers the events its
//!   received octets dispatched and no other; the exchange then fails as a truncated one
//!   does, so a host's choice of observing or retaining changes no output.
use super::{BYTE_ORDER_MARK, InvocationError, JsonLimits, JsonValue, Limits, Unread};

/// An error already returned, to return again.
fn again(error: &Unread) -> Unread {
    match *error {
        Unread::Bound(limit, maximum) => Unread::Bound(limit, maximum),
        Unread::ValueLimit(maximum) => Unread::ValueLimit(maximum),
        _ => InvocationError::execution_failed().into(),
    }
}

/// The fields an event keeps.
#[derive(Clone, Copy)]
enum Field {
    Data,
    Event,
    Id,
    Retry,
}
impl Field {
    fn named(name: &[u8]) -> Option<Self> {
        match name {
            b"data" => Some(Self::Data),
            b"event" => Some(Self::Event),
            b"id" => Some(Self::Id),
            b"retry" => Some(Self::Retry),
            _ => None,
        }
    }
}

/// Where the current line is.
#[derive(Clone, Copy)]
enum Line {
    /// In its field name, `named` octets of which are kept.
    Name,
    /// In the value of a field it keeps, and whether one leading space may still be removed.
    Value(Field, bool),
    /// In a comment or a field it ignores, to the line's end.
    Skip,
}

enum State {
    Open,
    Finished,
    /// The error that ended the stream, as `again` returns it.
    Failed(Unread),
}

/// Read complete content whole, as the array of every event it dispatches: what `failure`
/// sees of a non-2xx (OA32-039). The content stays within `limits.body_bytes`, the array's
/// length within `JsonLimits::max_bytes` and its values within `limits.nodes`.
pub(super) fn read(content: &[u8], limits: &Limits) -> Result<JsonValue, Unread> {
    if content.len() > limits.body_bytes {
        return Err(Unread::Bound("limits.body_bytes", limits.body_bytes));
    }
    let mut events = Events::new();
    let mut array = String::from("[");
    for &byte in content {
        let Some(event) = events.push(byte, limits)? else {
            continue;
        };
        if array.len() > 1 {
            array.push(',');
        }
        array.push_str(&event.text());
        if array.len() >= events.max {
            return Err(Unread::Bound("JsonLimits.max_bytes", events.max));
        }
    }
    events.finish(limits)?;
    array.push(']');
    // The content is within its bound; escapes can make the array longer than it is.
    let own = Limits {
        body_bytes: usize::MAX,
        ..limits.clone()
    };
    super::checked_json(array.as_bytes(), &own, |_, _| Ok(()))
}

pub(crate) struct Events {
    /// `JsonLimits::max_bytes`, the bound of each event object.
    max: usize,
    /// The octets of the current line, counted against `limits.body_bytes`.
    length: usize,
    /// The octets of a leading byte order mark matched so far, until the stream's first
    /// octets settle whether it has one.
    mark: Option<usize>,
    /// The previous octet was a CR, so an LF next ends no line.
    cr: bool,
    line: Line,
    /// The field name so far, never longer than the longest kept.
    name: [u8; 5],
    named: usize,
    /// The value of the current `event`, `id` or `retry` line.
    value: Vec<u8>,
    /// The block's `data` lines, each followed by LF, and whether there is one.
    data: Vec<u8>,
    has_data: bool,
    event: Option<Vec<u8>>,
    id: Option<Vec<u8>>,
    retry: Option<Vec<u8>>,
    state: State,
}

impl Events {
    pub(crate) fn new() -> Self {
        Self {
            max: JsonLimits::default().max_bytes,
            length: 0,
            mark: Some(0),
            cr: false,
            line: Line::Name,
            name: [0; 5],
            named: 0,
            value: Vec::new(),
            data: Vec::new(),
            has_data: false,
            event: None,
            id: None,
            retry: None,
            state: State::Open,
        }
    }

    /// Receive the next octet: the event it dispatches, if any.
    pub(crate) fn push(&mut self, byte: u8, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        self.open()?;
        let result = self.receive(byte, limits);
        self.settle(result)
    }

    /// End the stream. An event without its blank line is discarded, so this delivers none.
    pub(crate) fn finish(&mut self, _limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        if matches!(self.state, State::Finished) {
            return Ok(None);
        }
        self.open()?;
        self.state = State::Finished;
        Ok(None)
    }

    fn open(&self) -> Result<(), Unread> {
        match &self.state {
            State::Open => Ok(()),
            State::Failed(error) => Err(again(error)),
            State::Finished => Err(InvocationError::execution_failed().into()),
        }
    }

    fn settle<T>(&mut self, result: Result<T, Unread>) -> Result<T, Unread> {
        if let Err(error) = &result {
            self.state = State::Failed(again(error));
        }
        result
    }

    fn receive(&mut self, byte: u8, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        if let Some(matched) = self.mark {
            if byte == BYTE_ORDER_MARK[matched] {
                self.mark = (matched + 1 < BYTE_ORDER_MARK.len()).then_some(matched + 1);
                return Ok(None);
            }
            self.mark = None;
            // A prefix of the mark that is not one is content. It holds no line end.
            for &held in &BYTE_ORDER_MARK[..matched] {
                self.octet(held, limits)?;
            }
        }
        self.octet(byte, limits)
    }

    fn octet(&mut self, byte: u8, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        if std::mem::take(&mut self.cr) && byte == b'\n' {
            return Ok(None);
        }
        match byte {
            b'\r' => {
                self.cr = true;
                self.end_line(limits)
            }
            b'\n' => self.end_line(limits),
            _ => {
                self.length = self.length.saturating_add(1);
                if self.length > limits.body_bytes {
                    return Err(Unread::Bound("limits.body_bytes", limits.body_bytes));
                }
                self.add(byte, limits)?;
                Ok(None)
            }
        }
    }

    fn add(&mut self, byte: u8, limits: &Limits) -> Result<(), Unread> {
        match self.line {
            Line::Name if byte == b':' => {
                // An empty name, a comment, names no field either.
                self.line = match Field::named(&self.name[..self.named]) {
                    Some(field) => Line::Value(field, true),
                    None => Line::Skip,
                };
            }
            Line::Name if self.named == self.name.len() => self.line = Line::Skip,
            Line::Name => {
                self.name[self.named] = byte;
                self.named += 1;
            }
            Line::Value(field, first) => {
                self.line = Line::Value(field, false);
                if first && byte == b' ' {
                    return Ok(());
                }
                self.room(limits)?;
                match field {
                    Field::Data => self.data.push(byte),
                    _ => self.value.push(byte),
                }
            }
            Line::Skip => {}
        }
        Ok(())
    }

    fn end_line(&mut self, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        let line = std::mem::replace(&mut self.line, Line::Name);
        self.length = 0;
        let named = std::mem::take(&mut self.named);
        let field = match line {
            Line::Name if named == 0 => return self.dispatch(limits),
            Line::Name => match Field::named(&self.name[..named]) {
                Some(field) => field,
                None => return Ok(None),
            },
            Line::Value(field, _) => field,
            Line::Skip => return Ok(None),
        };
        let value = std::mem::take(&mut self.value);
        match field {
            Field::Data => {
                self.room(limits)?;
                self.data.push(b'\n');
                self.has_data = true;
            }
            Field::Event => self.event = Some(value),
            Field::Id if !value.contains(&0) => self.id = Some(value),
            Field::Retry if !value.is_empty() && value.iter().all(u8::is_ascii_digit) => {
                self.retry = Some(value);
            }
            Field::Id | Field::Retry => {}
        }
        Ok(None)
    }

    /// Whether the block may keep one octet more, within the bound on one item and the room of
    /// one event object.
    fn room(&self, limits: &Limits) -> Result<(), Unread> {
        let kept = [&self.event, &self.id, &self.retry]
            .into_iter()
            .flatten()
            .map(Vec::len)
            .fold(self.data.len() + self.value.len(), usize::saturating_add);
        if kept >= limits.body_bytes {
            return Err(Unread::Bound("limits.body_bytes", limits.body_bytes));
        }
        if kept >= self.max {
            return Err(Unread::Bound("JsonLimits.max_bytes", self.max));
        }
        Ok(())
    }

    /// The block's event object, if it has `data`; the block ends either way.
    fn dispatch(&mut self, limits: &Limits) -> Result<Option<JsonValue>, Unread> {
        let mut data = std::mem::take(&mut self.data);
        let (event, id, retry) = (self.event.take(), self.id.take(), self.retry.take());
        if !std::mem::take(&mut self.has_data) {
            return Ok(None);
        }
        // The LF after the last line.
        data.pop();
        let mut text = String::from("{\"data\":");
        string(&mut text, &data)?;
        for (name, value) in [("event", event), ("id", id)] {
            if let Some(value) = value {
                text.push_str(",\"");
                text.push_str(name);
                text.push_str("\":");
                string(&mut text, &value)?;
            }
        }
        if let Some(digits) = retry {
            let start = digits.iter().position(|&b| b != b'0');
            let digits = &digits[start.unwrap_or(digits.len() - 1)..];
            text.push_str(",\"retry\":");
            text.extend(digits.iter().copied().map(char::from));
        }
        text.push('}');
        if text.len() > self.max {
            return Err(Unread::Bound("JsonLimits.max_bytes", self.max));
        }
        // Escapes can make the text longer than the octets received, so only the bound of
        // the event object applies to its length.
        let own = Limits {
            body_bytes: usize::MAX,
            ..limits.clone()
        };
        super::checked_json(text.as_bytes(), &own, |_, _| Ok(()))
            .map(Some)
            .map_err(|error| match error {
                Unread::ValueLimit(maximum) => Unread::ValueLimit(maximum),
                Unread::Bound(limit, maximum) => Unread::Bound(limit, maximum),
                _ => InvocationError::execution_failed().into(),
            })
    }
}

/// Append octets as a JSON string, each invalid UTF-8 sequence replaced by U+FFFD.
fn string(text: &mut String, octets: &[u8]) -> Result<(), Unread> {
    let decoded = String::from_utf8_lossy(octets);
    let quoted = serde_json_compat::to_string(decoded.as_ref())
        .map_err(|_| Unread::from(InvocationError::execution_failed()))?;
    text.push_str(&quoted);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type Deliveries = (Vec<(usize, String)>, Result<(), (usize, Unread)>);

    /// Each event delivered with the index of the octet that dispatched it, and where an
    /// error came, the length for `finish`.
    fn deliveries(events: &mut Events, bytes: &[u8], limits: &Limits) -> Deliveries {
        let mut delivered = Vec::new();
        for (at, &byte) in bytes.iter().enumerate() {
            match events.push(byte, limits) {
                Ok(event) => delivered.extend(event.map(|e| (at, e.text().into_owned()))),
                Err(e) => return (delivered, Err((at, e))),
            }
        }
        let end = match events.finish(limits) {
            Ok(event) => {
                assert!(event.is_none(), "finish never dispatches");
                Ok(())
            }
            Err(e) => Err((bytes.len(), e)),
        };
        (delivered, end)
    }

    /// The events of a whole stream, which must end without error.
    fn read(bytes: &[u8]) -> Vec<String> {
        let (delivered, end) = deliveries(&mut Events::new(), bytes, &Limits::default());
        assert!(end.is_ok(), "{:?}", String::from_utf8_lossy(bytes));
        delivered.into_iter().map(|(_, e)| e).collect()
    }

    #[test]
    fn no_octet_past_the_bound_is_stored() {
        let limits = Limits {
            body_bytes: 64,
            ..Limits::default()
        };
        // The last octet over the bound is one of the value, then the LF that ends a line.
        for (bytes, at) in [
            (b"data:xxxxxxx\n".repeat(8), 13 * 8),
            (b"data:xxxxxxx\n".repeat(9), 13 * 8 + 5),
            (
                [b"data:xxxxxxx\n".repeat(7), b"data:xxxxxxxx\n".to_vec()].concat(),
                13 * 8,
            ),
        ] {
            let mut events = Events::new();
            let (_, end) = deliveries(&mut events, &bytes, &limits);
            match end {
                Err((index, Unread::Bound("limits.body_bytes", 64))) => assert_eq!(index, at),
                other => assert!(other.is_ok() && bytes.len() == at, "{other:?}"),
            }
            assert!(events.data.capacity() <= 64, "{}", events.data.capacity());
        }
    }

    #[test]
    fn events_follow_the_whatwg_field_rules() {
        for (bytes, expected) in [
            // One leading space is removed, and only one. A value keeps later colons.
            (&b"data: a\n\n"[..], &[r#"{"data":"a"}"#][..]),
            (b"data:a\n\n", &[r#"{"data":"a"}"#]),
            (b"data:  a\n\n", &[r#"{"data":" a"}"#]),
            (b"data:\ta\n\n", &[r#"{"data":"\ta"}"#]),
            (b"data: a:b\n\n", &[r#"{"data":"a:b"}"#]),
            // Data lines join with LF; JSON stays a string.
            (b"data: 1\ndata: 2\n\n", &[r#"{"data":"1\n2"}"#]),
            (b"data: {\"a\":1}\n\n", &[r#"{"data":"{\"a\":1}"}"#]),
            (b"data: 12\n\n", &[r#"{"data":"12"}"#]),
            // An empty data line dispatches the empty string; a field without a colon has
            // an empty value.
            (b"data\n\n", &[r#"{"data":""}"#]),
            (b"data:\n\n", &[r#"{"data":""}"#]),
            (b"data\ndata\n\n", &[r#"{"data":"\n"}"#]),
            // No data line, no event, and nothing carried to the next block.
            (
                b"event: e\nid: 1\nretry: 5\n\ndata: x\n\n",
                &[r#"{"data":"x"}"#],
            ),
            (b"\n\n\n", &[]),
            // Only fields the block supplied, the last valid of each.
            (
                b"event: a\nevent: b\nid: 1\nid: 2\nretry: 3\nretry: 4\ndata: x\n\n",
                &[r#"{"data":"x","event":"b","id":"2","retry":4}"#],
            ),
            (
                b"event:\nid\ndata: x\n\n",
                &[r#"{"data":"x","event":"","id":""}"#],
            ),
            (
                b"id: 1\nid: a\0b\ndata: x\n\n",
                &[r#"{"data":"x","id":"1"}"#],
            ),
            (b"id: \0\ndata: x\n\n", &[r#"{"data":"x"}"#]),
            // Retry: ASCII digits, exact, leading zeros allowed; anything else is ignored.
            (b"retry: 007\ndata: x\n\n", &[r#"{"data":"x","retry":7}"#]),
            (b"retry: 000\ndata: x\n\n", &[r#"{"data":"x","retry":0}"#]),
            (
                b"retry: 123456789012345678901234567890\ndata: x\n\n",
                &[r#"{"data":"x","retry":123456789012345678901234567890}"#],
            ),
            (
                b"retry: 3\nretry: x\ndata: x\n\n",
                &[r#"{"data":"x","retry":3}"#],
            ),
            (
                b"retry\nretry:\nretry: -1\nretry: 1.5\nretry: 1 \nretry: \xd9\xa1\ndata: x\n\n",
                &[r#"{"data":"x"}"#],
            ),
            // Comments, unknown fields and other case are ignored.
            (b": data: x\n\n", &[]),
            (b":\ndata: x\n: c\n\n", &[r#"{"data":"x"}"#]),
            (b"Data: x\nDATA: y\ndatax: z\nfoo: w\nfoo\n\n", &[]),
            (
                b"data: x\nfoo: y\nextremely-long-name: z\n\n",
                &[r#"{"data":"x"}"#],
            ),
            // NUL in data is kept, escaped.
            (b"data: a\0b\n\n", &[r#"{"data":"a\u0000b"}"#]),
            // An event without its blank line at the end is discarded.
            (b"data: x\n", &[]),
            (b"data: x", &[]),
            (b"data: x\n\ndata: y\n", &[r#"{"data":"x"}"#]),
        ] {
            assert_eq!(
                read(bytes),
                expected,
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn lines_end_at_cr_lf_or_crlf_and_events_arrive_with_their_blank_line() {
        let limits = Limits::default();
        for (bytes, expected) in [
            (&b"data: a\n\n"[..], &[(8, "a")][..]),
            // A CR dispatches at once; the LF that may follow it ends nothing.
            (b"data: a\r\r", &[(8, "a")]),
            (b"data: a\r\r\ndata: b\r\n\r\n", &[(8, "a"), (19, "b")]),
            (
                b"data: a\r\ndata: b\r\rdata: c\n\n",
                &[(17, "a\nb"), (26, "c")],
            ),
            // CR LF CR is a line, then a blank line.
            (b"data: a\r\n\r", &[(9, "a")]),
        ] {
            let (delivered, end) = deliveries(&mut Events::new(), bytes, &limits);
            assert!(end.is_ok());
            let event = |data: &str| {
                let data = serde_json_compat::to_string(data).unwrap();
                format!(r#"{{"data":{data}}}"#)
            };
            let expected: Vec<_> = expected
                .iter()
                .map(|&(at, data)| (at, event(data)))
                .collect();
            assert_eq!(delivered, expected, "{:?}", String::from_utf8_lossy(bytes));
        }
    }

    #[test]
    fn the_stream_is_utf8_with_one_optional_byte_order_mark() {
        for (bytes, expected) in [
            (&b"\xEF\xBB\xBFdata: a\n\n"[..], &[r#"{"data":"a"}"#][..]),
            (b"\xEF\xBB\xBF: c\n\ndata: a\n\n", &[r#"{"data":"a"}"#]),
            (b"\xEF\xBB\xBF\n\n", &[]),
            // A second mark is part of the field name, which is then unknown.
            (b"\xEF\xBB\xBF\xEF\xBB\xBFdata: a\n\n", &[]),
            // A mark that is not the stream's first octets stays in the value.
            (b"data: \xEF\xBB\xBFa\n\n", &["{\"data\":\"\u{feff}a\"}"]),
            // A partial mark is content, replaced as invalid UTF-8.
            (b"\xEF\xBBdata: a\n\n", &[]),
            // Invalid sequences become U+FFFD, a maximal subpart at a time.
            (b"data: \xff\xfe\n\n", &["{\"data\":\"\u{fffd}\u{fffd}\"}"]),
            (b"data: \xE2\x82\n\n", &["{\"data\":\"\u{fffd}\"}"]),
            (
                b"data: \xE2\x82\ndata: x\n\n",
                &["{\"data\":\"\u{fffd}\\nx\"}"],
            ),
            (b"data: caf\xC3\xA9\n\n", &["{\"data\":\"caf\u{e9}\"}"]),
            (
                b"event: \xC3\nid: \xC3\ndata\n\n",
                &["{\"data\":\"\",\"event\":\"\u{fffd}\",\"id\":\"\u{fffd}\"}"],
            ),
        ] {
            assert_eq!(
                read(bytes),
                expected,
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn events_keep_the_limits_and_an_error_ends_the_stream() {
        let limits = |body_bytes, nodes, depth| Limits {
            body_bytes,
            nodes,
            depth,
            ..Limits::default()
        };
        let two: &[u8] = b"data: a\n\ndata: b\n\n";
        fn run(bytes: &[u8], limits: Limits) -> Deliveries {
            deliveries(&mut Events::new(), bytes, &limits)
        }
        // The octets of each line count alone, a comment's too.
        let (delivered, end) = run(two, limits(7, 64, 64));
        assert_eq!((delivered.len(), end.is_ok()), (2, true));
        let (delivered, end) = run(two, limits(6, 64, 64));
        assert!(delivered.is_empty());
        assert!(matches!(
            end,
            Err((6, Unread::Bound("limits.body_bytes", 6)))
        ));
        assert!(
            run(&b":keepalive\n".repeat(9), limits(10, 64, 64))
                .1
                .is_ok()
        );
        assert!(matches!(
            run(b"\n:\n:keepalive\n", limits(9, 64, 64)).1,
            Err((12, Unread::Bound("limits.body_bytes", 9)))
        ));
        // So does what a block keeps: here two octets a line, each value with its LF.
        assert!(matches!(
            run(&b"data: a\n".repeat(9), limits(7, 64, 64)).1,
            Err((31, Unread::Bound("limits.body_bytes", 7)))
        ));
        // The values of each event count alone: its object and member values.
        let (delivered, end) = run(two, limits(64, 2, 64));
        assert_eq!((delivered.len(), end.is_ok()), (2, true));
        let (delivered, end) = run(b"data: a\n\nid: 1\ndata: a\n\n", limits(64, 2, 64));
        assert_eq!(delivered.len(), 1);
        assert!(matches!(end, Err((23, Unread::ValueLimit(2)))));
        // Content read whole counts as a whole, with the array of every event.
        assert!(super::read(two, &limits(18, 5, 64)).is_ok());
        assert!(matches!(
            super::read(two, &limits(17, 5, 64)),
            Err(Unread::Bound("limits.body_bytes", 17))
        ));
        assert!(matches!(
            super::read(two, &limits(18, 4, 64)),
            Err(Unread::ValueLimit(4))
        ));
        // Depth applies to each event object.
        assert_eq!(run(two, limits(64, 64, 1)).0.len(), 2);
        assert!(matches!(
            run(two, limits(64, 64, 0)),
            (delivered, Err((8, Unread::Bound("limits.depth", 0)))) if delivered.is_empty()
        ));
        // A block is bounded as it is received, and an event's escaped text as a whole.
        let mut events = Events::new();
        events.max = 16;
        let (delivered, end) =
            deliveries(&mut events, b"data: 0123456789abcdefg", &Limits::default());
        assert!(delivered.is_empty());
        assert!(matches!(
            end,
            Err((22, Unread::Bound("JsonLimits.max_bytes", 16)))
        ));
        // `{"data":"\u0001"}` is 17 octets, and each further escape adds six.
        let mut events = Events::new();
        events.max = 20;
        let (delivered, end) = deliveries(&mut events, b"data: \x01\n\n", &Limits::default());
        assert_eq!(delivered, vec![(8, r#"{"data":"\u0001"}"#.to_owned())]);
        assert!(end.is_ok());
        let mut events = Events::new();
        events.max = 20;
        let (_, end) = deliveries(&mut events, b"data: \x01\x01\n\n", &Limits::default());
        assert!(matches!(
            end,
            Err((9, Unread::Bound("JsonLimits.max_bytes", 20)))
        ));
        // Comments and unknown fields keep nothing.
        let mut events = Events::new();
        events.max = 4;
        let long = format!(":{}\nfoo: {}\n\n", "c".repeat(64), "f".repeat(64));
        assert!(
            deliveries(&mut events, long.as_bytes(), &Limits::default())
                .1
                .is_ok()
        );
        // The error ends the stream.
        let limits = limits(9, 64, 64);
        let mut events = Events::new();
        let (delivered, end) = deliveries(&mut events, b"data: a\n\ndata: long\n\n", &limits);
        assert_eq!(delivered.len(), 1);
        let failed = format!("{:?}", end.map_err(|(_, e)| e));
        assert_eq!(
            format!("{:?}", events.push(b'\n', &limits).map(|_| ())),
            failed
        );
        assert_eq!(format!("{:?}", events.finish(&limits).map(|_| ())), failed);
    }

    #[test]
    fn events_retain_one_block_at_a_time() {
        // Far more events, octets and values than one event may have.
        let limits = Limits {
            body_bytes: 8,
            nodes: 4,
            ..Limits::default()
        };
        let mut events = Events::new();
        let mut delivered = 0;
        for _ in 0..10_000 {
            for &byte in b":idle\nevent: e\nid: 1\ndata: 12\n\n" {
                delivered += usize::from(events.push(byte, &limits).unwrap().is_some());
            }
        }
        assert!(events.finish(&limits).unwrap().is_none());
        assert_eq!(delivered, 10_000);
        assert!(events.data.capacity() <= 16 && events.value.capacity() <= 16);
    }
}
