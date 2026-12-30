//! How the content of one part becomes text or octets: its charset and its transfer coding.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dynamic_openapi_client::inspect::MediaType;

/// What the parts stand in, which decides what one of them says by leaving something out.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Within {
    /// A form, with the charset of its plain text.
    Form(Charset),
    Digest,
    Other,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Charset {
    Utf8,
    Ascii,
}
impl Charset {
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Ascii => "us-ascii",
        }
    }
    pub fn named(name: &str) -> Option<Self> {
        let mut all = [Self::Utf8, Self::Ascii].into_iter();
        all.find(|it| it.name().eq_ignore_ascii_case(name))
    }
    /// The charset of a part, or nothing where it is one that is not read here. Without a
    /// parameter, the standard of the media type says it, and `text/plain` alone takes the
    /// form's (RFC 6657 sections 3 and 4, RFC 7578 section 4.6).
    pub fn of(media: &MediaType, content: &[u8], within: Within) -> Option<Self> {
        let (text, subtype) = (media.top_level() == "text", media.subtype());
        // RFC 7303 has one rule for all of these.
        let xml = matches!(subtype, "xml" | "xml-external-parsed-entity" | "xml-dtd")
            || subtype.ends_with("+xml");
        let css = text && subtype == "css";
        // The octets of a byte order mark come before the parameter (RFC 7303 section 3.2,
        // RFC 9239 section 4.2, CSS Syntax section 3.2, the HTML Standard for `text/html`).
        let marked = xml || css || text && matches!(subtype, "html" | "javascript");
        if marked && content.starts_with(b"\xEF\xBB\xBF") {
            return Some(Self::Utf8);
        }
        if let Some(name) = media.parameter("charset") {
            return Self::named(name);
        }
        if xml && let Some(name) = xml_encoding(content) {
            return Self::named(name);
        }
        if css && let Some(name) = css_encoding(content) {
            return Self::named(name);
        }
        Some(match within {
            _ if !text || xml => Self::Utf8,
            // The HTML Standard, CSS Syntax section 3.2, RFC 7111 section 5.1, RFC 9239
            // section 4.2, RFC 5545 section 3.1.4 and RFC 6350 section 3.1.
            _ if matches!(
                subtype,
                "html" | "event-stream" | "css" | "csv" | "javascript" | "calendar" | "vcard"
            ) =>
            {
                Self::Utf8
            }
            Within::Form(charset) => charset,
            // RFC 2046 section 4.1.2, which RFC 6657 keeps where a type says nothing.
            _ => Self::Ascii,
        })
    }
}

/// The encoding that an XML or text declaration names (XML 1.0 section 4.3.3).
fn xml_encoding(content: &[u8]) -> Option<&str> {
    let start = content.strip_prefix(b"<?xml")?;
    let end = start.windows(2).position(|two| two == b"?>")?;
    let declaration = std::str::from_utf8(&start[..end]).ok()?;
    let (before, after) = declaration.split_once("encoding")?;
    if !before.starts_with([' ', '\t', '\r', '\n']) {
        return None;
    }
    let value = after.trim_start().strip_prefix('=')?.trim_start();
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    Some(value[1..].split_once(quote)?.0)
}
/// The encoding that a style sheet names, UTF-8 where it says UTF-16 (CSS Syntax section 3.2).
fn css_encoding(content: &[u8]) -> Option<&str> {
    let start = content.strip_prefix(b"@charset \"")?;
    let end = start.iter().position(|byte| *byte == b'"')?;
    let name = std::str::from_utf8(&start[..end]).ok()?;
    let utf16 = ["utf-16", "utf-16le", "utf-16be"];
    (start[end + 1..].starts_with(b";") && !utf16.iter().any(|it| it.eq_ignore_ascii_case(name)))
        .then_some(name)
}

/// The octets of a Base64 transfer coding. Line breaks and whatever else is not in the
/// alphabet are ignored, as RFC 2045 section 6.8 asks.
pub(super) fn base64(content: &[u8]) -> Option<Vec<u8>> {
    let known = |byte: &u8| byte.is_ascii_alphanumeric() || b"+/=".contains(byte);
    let known: Vec<u8> = content.iter().copied().filter(known).collect();
    STANDARD.decode(known).ok()
}
/// The octets of a quoted-printable transfer coding (RFC 2045 section 6.7). Lowercase digits
/// are read, as that section allows, and nothing else that it calls illegal.
pub(super) fn quoted_printable(content: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(content)
        .ok()
        .filter(|text| text.is_ascii())?;
    let mut octets = Vec::with_capacity(text.len());
    let mut lines = text.split("\r\n").peekable();
    while let Some(line) = lines.next() {
        // A transport may have added blanks at the end of a line.
        let line = line.trim_end_matches([' ', '\t']);
        if line.bytes().any(|it| it.is_ascii_control() && it != b'\t') {
            return None;
        }
        let whole = line.strip_suffix('=');
        let mut pieces = whole.unwrap_or(line).split('=');
        octets.extend(pieces.next().unwrap_or_default().bytes());
        for piece in pieces {
            let digits =
                (piece.get(..2)).filter(|two| two.bytes().all(|it| it.is_ascii_hexdigit()));
            octets.push(u8::from_str_radix(digits?, 16).ok()?);
            octets.extend(piece[2..].bytes());
        }
        if whole.is_none() && lines.peek().is_some() {
            octets.extend(b"\r\n");
        }
    }
    Some(octets)
}
