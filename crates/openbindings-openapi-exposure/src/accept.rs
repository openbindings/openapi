//! What a request's `Accept` says of a representation (RFC 9110 §12.5.1).
use dynamic_openapi_client::inspect::MediaType;
use http::{HeaderMap, header};

/// One media range, and its weight in thousandths.
pub(crate) struct Range {
    media: MediaType,
    weight: u16,
}

/// Every range that can be read. A member that is none says nothing, so it is passed over:
/// callers do send such, as Java's `HttpURLConnection` with `*; q=.2`.
pub(crate) fn ranges(headers: &HeaderMap) -> Vec<Range> {
    let mut all = Vec::new();
    for line in headers.get_all(header::ACCEPT) {
        let line = String::from_utf8_lossy(line.as_bytes());
        all.extend(members(&line).filter_map(Range::read));
    }
    all
}

/// The members of a list, split at each comma outside a quoted text.
fn members(line: &str) -> impl Iterator<Item = &str> {
    let (mut quoted, mut escaped) = (false, false);
    line.split(move |c: char| {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' => return !quoted,
            _ => {}
        }
        false
    })
}

impl Range {
    fn read(text: &str) -> Option<Self> {
        let media = MediaType::parse(text.trim_matches([' ', '\t']))?;
        let (kind, sub) = (media.top_level(), media.subtype());
        let plain = |part: &str| !part.contains('*');
        if media.essence() != "*/*" && !(plain(kind) && (sub == "*" || plain(sub))) {
            return None;
        }
        let weight = media.parameter("q").map_or(1000, thousandths);
        Some(Self { media, weight })
    }
    /// How closely this range names a media type, if it does.
    fn names(&self, media: &MediaType) -> Option<(u8, usize)> {
        let rank = match self.media.subtype() {
            _ if self.media.essence() == media.essence() => 2,
            "*" if self.media.top_level() == media.top_level() => 1,
            "*" if self.media.top_level() == "*" => 0,
            _ => return None,
        };
        let stated = || {
            let all = self.media.parameters();
            all.filter(|(name, _)| *name != "q")
        };
        // A charset says nothing of JSON (RFC 8259 §11).
        let same = stated().all(|(name, value)| {
            media.parameter(name) == Some(value) || (name == "charset" && media.is_json())
        });
        same.then(|| (rank, stated().count()))
    }
}

/// A weight that is written wrongly says nothing, and counts as 1. `.2` is read as `0.2`.
fn thousandths(text: &str) -> u16 {
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    let digits = |it: &str| it.bytes().all(|byte| byte.is_ascii_digit());
    let zeros = |it: &str| it.bytes().all(|byte| byte == b'0');
    if !digits(whole) || !digits(part) || (whole.is_empty() && part.is_empty()) || !zeros(whole) {
        return 1000;
    }
    let mut part = part.bytes();
    let first = (0..3).fold(0, |sum, _| {
        sum * 10 + part.next().map_or(0, |byte| u16::from(byte - b'0'))
    });
    // More digits than the three that a weight can have. Only a zero refuses.
    first.max(u16::from(part.any(|byte| byte != b'0')))
}

/// The weight that the closest range gives to a media type. Zero is a refusal.
pub(crate) fn weight(ranges: &[Range], media: &str) -> u16 {
    let media = MediaType::parse(media).expect("a fixed media type");
    let closest = ranges.iter();
    let closest = closest.filter_map(|range| Some((range.names(&media)?, range.weight)));
    closest.max().map_or(0, |(_, weight)| weight)
}
