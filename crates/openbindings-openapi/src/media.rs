//! Media types: request media, which media type a body is sent as, and the `Accept` field.
//!
//! A media type or range is read as RFC 9110 section 8.3.1 writes it. Type, subtype and
//! parameter names compare ignoring ASCII case, and so does a `charset` value; other values
//! compare exactly, a quoted value equal to the same unquoted one.
//!
//! A binding's `media` names a concrete media type. The applicable declared key is the most
//! specific one matching it (RFC 9110 section 12.5.1): a key matches when its type and
//! subtype equal `media`'s or are wildcards, and `media` carries each of the key's
//! parameters with an equal value. `type/subtype` ranks before `type/*`, which ranks before
//! `*/*`; within a rank, a key with more parameters is more specific, and a tie makes the
//! binding unusable for content. Without `media`, a single concrete declared key is used, a
//! single `*/*` or `application/*` resolves to `application/json`, and among several keys
//! exactly one concrete JSON type (`application/json` or any `+json` subtype) is used.
//! Otherwise a body cannot be sent. Two declared keys equal under these comparisons, and a
//! key that is not a media type or range, carries `boundary` or holds CR or LF, make the
//! request body unusable. This implementation sends JSON media only.
use dynamic_openapi_client::inspect::RequestBodyDescription;

/// Whether `b` is a token character (RFC 9110 section 5.6.2).
fn token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}
fn token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(token_char)
}
/// Optional whitespace (RFC 9110 section 5.6.3).
fn ows(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// One media type or range, its names lowercase and its parameter values unquoted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Media {
    kind: String,
    subtype: String,
    /// Each parameter's lowercase name and its value, a `charset` value lowercase.
    parameters: Vec<(String, String)>,
}
impl Media {
    /// Read `type "/" subtype *( OWS ";" OWS parameter )`, where `type/*` and `*/*` are
    /// ranges. `None` when the text is not one media type or range, or holds CR or LF.
    pub fn parse(text: &str) -> Option<Self> {
        if text.contains(['\r', '\n']) {
            return None;
        }
        let text = text.trim_matches([' ', '\t']);
        let (head, mut rest) = text.split_once(';').map_or((text, ""), |(h, r)| (h, r));
        let (kind, subtype) = head.trim_end_matches([' ', '\t']).split_once('/')?;
        if !token(kind) || !token(subtype) || (kind == "*" && subtype != "*") {
            return None;
        }
        let mut parameters = Vec::new();
        loop {
            rest = ows(rest);
            if rest.is_empty() {
                break;
            }
            if let Some(after) = rest.strip_prefix(';') {
                rest = after;
                continue;
            }
            let (name, after) = rest.split_once('=')?;
            if !token(name) {
                return None;
            }
            let (value, after) = if let Some(quoted) = after.strip_prefix('"') {
                let mut value = String::new();
                let mut chars = quoted.char_indices();
                let mut end = None;
                while let Some((at, c)) = chars.next() {
                    match c {
                        '"' => {
                            end = Some(at + 1);
                            break;
                        }
                        '\\' => value.push(chars.next()?.1),
                        c => value.push(c),
                    }
                }
                (value, &quoted[end?..])
            } else {
                let end = after.find([';', ' ', '\t']).unwrap_or(after.len());
                if !token(&after[..end]) {
                    return None;
                }
                (after[..end].to_owned(), &after[end..])
            };
            let after = ows(after);
            if !after.is_empty() && !after.starts_with(';') {
                return None;
            }
            let name = name.to_ascii_lowercase();
            let value = if name == "charset" {
                value.to_ascii_lowercase()
            } else {
                value
            };
            parameters.push((name, value));
            rest = after;
        }
        Some(Self {
            kind: kind.to_ascii_lowercase(),
            subtype: subtype.to_ascii_lowercase(),
            parameters,
        })
    }
    fn concrete(&self) -> bool {
        self.kind != "*" && self.subtype != "*"
    }
    /// Whether this is a JSON media type: `application/json`, or any `+json` subtype.
    fn json(&self) -> bool {
        self.concrete()
            && ((self.kind == "application" && self.subtype == "json")
                || self.subtype.ends_with("+json"))
    }
    fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
    /// Whether a parameter names the same thing twice, or names the boundary, which the
    /// kinds choose themselves.
    fn defective(&self) -> bool {
        self.parameter("boundary").is_some()
            || self
                .parameters
                .iter()
                .enumerate()
                .any(|(i, (n, _))| self.parameters[..i].iter().any(|(m, _)| m == n))
    }
    /// The same parameters, in any order.
    fn same(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.subtype == other.subtype
            && self.parameters.len() == other.parameters.len()
            && self
                .parameters
                .iter()
                .all(|(n, v)| other.parameter(n) == Some(v.as_str()))
    }
    /// How specifically this declared key matches the concrete `media`: its rank, a range
    /// below a concrete type, then its number of parameters. `None` when it does not match.
    fn rank(&self, media: &Self) -> Option<(u8, usize)> {
        let matches = (self.kind == "*" || self.kind == media.kind)
            && (self.subtype == "*" || self.subtype == media.subtype)
            && self
                .parameters
                .iter()
                .all(|(n, v)| media.parameter(n) == Some(v.as_str()));
        matches.then(|| {
            (
                u8::from(self.kind != "*") + u8::from(self.subtype != "*"),
                self.parameters.len(),
            )
        })
    }
    /// The one spelling `Accept` uses: lowercase type, subtype and parameter names, a
    /// lowercase `charset` value, parameters in ascending order of name, `; ` between, and a
    /// value quoted only when a token cannot hold it.
    pub fn canonical(&self) -> String {
        let mut parameters: Vec<_> = self.parameters.iter().collect();
        parameters.sort();
        let mut out = format!("{}/{}", self.kind, self.subtype);
        for (name, value) in parameters {
            out.push_str("; ");
            out.push_str(name);
            out.push('=');
            if token(value) {
                out.push_str(value);
            } else {
                out.push('"');
                for c in value.chars() {
                    if matches!(c, '"' | '\\') {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
        }
        out
    }
}

/// Whether binding data's `media` is a media type the kinds can read: one concrete media
/// type, with no `*`, no `boundary` parameter and no CR or LF. Whether it matches a
/// declared key is the target's to say.
pub(crate) fn valid(media: &str) -> bool {
    Media::parse(media).is_some_and(|m| m.concrete() && !m.defective())
}

/// The `Accept` field from the target's response media keys, `Ok(None)` when none are
/// declared: each key in its canonical spelling, equal spellings once, in ascending order of
/// that spelling, joined by `, ` without weights. A key that is not a media range, or that
/// carries `q`, makes the target unusable.
pub(crate) fn accept<'k>(keys: impl Iterator<Item = &'k str>) -> Result<Option<String>, ()> {
    let mut ranges = std::collections::BTreeSet::new();
    for key in keys {
        let media = Media::parse(key).ok_or(())?;
        if media.parameter("q").is_some() {
            return Err(());
        }
        ranges.insert(media.canonical());
    }
    Ok((!ranges.is_empty()).then(|| ranges.into_iter().collect::<Vec<_>>().join(", ")))
}

/// One declared key: as written, and as read.
struct Key {
    written: String,
    media: Media,
}

/// A declared request body's media keys.
pub(crate) struct RequestMedia {
    keys: Vec<Key>,
    /// A key is not a media type or range, carries `boundary` or repeats another, so no
    /// body can be sent.
    unusable: bool,
}
impl RequestMedia {
    /// Admit a declared request body. This implementation supports a body only when one of
    /// its keys is a JSON type or a range matching `application/json`, and no JSON key
    /// declares an `encoding`.
    pub fn declared(body: &RequestBodyDescription) -> Result<Self, &'static str> {
        if body.media_unrestricted {
            return Err("request-media-unimplemented");
        }
        Self::from_keys(
            body.media
                .iter()
                .map(|media| (media.media_type.as_str(), media.encoding.is_some())),
        )
    }
    fn from_keys<'k>(
        declared: impl ExactSizeIterator<Item = (&'k str, bool)>,
    ) -> Result<Self, &'static str> {
        let mut keys: Vec<Key> = Vec::with_capacity(declared.len());
        let mut unusable = false;
        let mut sendable = false;
        for (written, encoded) in declared {
            let Some(media) = Media::parse(written) else {
                unusable = true;
                continue;
            };
            let sends_json = media.json()
                || (media.subtype == "*" && matches!(media.kind.as_str(), "*" | "application"));
            if sends_json && encoded {
                return Err("request-encoding-unimplemented");
            }
            sendable |= sends_json;
            unusable |= media.defective() || keys.iter().any(|k| k.media.same(&media));
            keys.push(Key {
                written: written.to_owned(),
                media,
            });
        }
        if !sendable {
            return Err("request-media-unimplemented");
        }
        Ok(Self { keys, unusable })
    }
    pub fn retained_bytes(&self) -> usize {
        self.keys.iter().fold(0usize, |n, key| {
            n.saturating_add(2 * key.written.len() + 64)
        })
    }
    /// The most specific declared key matching a concrete media type. `Err` for a tie
    /// between equally specific keys, `Ok(None)` when none matches.
    fn applicable(&self, media: &Media) -> Result<Option<&Key>, ()> {
        let mut best: Option<((u8, usize), &Key)> = None;
        let mut tied = false;
        for key in &self.keys {
            let Some(rank) = key.media.rank(media) else {
                continue;
            };
            match &best {
                Some((top, _)) if rank < *top => {}
                Some((top, _)) if rank == *top => tied = true,
                _ => {
                    best = Some((rank, key));
                    tied = false;
                }
            }
        }
        if tied {
            Err(())
        } else {
            Ok(best.map(|(_, k)| k))
        }
    }
    /// Whether a binding's `media` matches a declared key. A binding whose `media`
    /// matches none is unusable.
    pub fn matches(&self, media: &str) -> bool {
        Media::parse(media)
            .is_some_and(|m| m.concrete() && !matches!(self.applicable(&m), Ok(None)))
    }
    /// The `Content-Type` a body is sent with, from the binding's `media` when it names
    /// one, or `None` when no body can be sent: the declarations decide nothing, the request
    /// body is unusable, two keys tie, or the media is not JSON, the only media this
    /// implementation sends.
    pub fn elect<'a>(&'a self, media: Option<&'a str>) -> Option<&'a str> {
        if self.unusable {
            return None;
        }
        let sent = match media {
            Some(media) => {
                let parsed = Media::parse(media)?;
                self.applicable(&parsed).ok()??;
                media.trim_matches([' ', '\t'])
            }
            None => match self.keys.as_slice() {
                [only] if only.media.concrete() => only.written.trim_matches([' ', '\t']),
                [only]
                    if only.media.subtype == "*"
                        && matches!(only.media.kind.as_str(), "*" | "application") =>
                {
                    "application/json"
                }
                [_] => return None,
                keys => {
                    let mut concrete = keys.iter().filter(|k| k.media.json());
                    let one = concrete.next()?;
                    if concrete.next().is_some() {
                        return None;
                    }
                    one.written.trim_matches([' ', '\t'])
                }
            },
        };
        Media::parse(sent)?.json().then_some(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::{Media, RequestMedia, accept};

    fn media(keys: &[&str]) -> RequestMedia {
        RequestMedia::from_keys(keys.iter().map(|k| (*k, false))).unwrap()
    }

    #[test]
    fn without_media_the_declarations_decide_or_no_body_is_sent() {
        for (keys, sent) in [
            (&["application/json"][..], Some("application/json")),
            (&["Application/JSON"], Some("Application/JSON")),
            (
                &["application/json; charset=utf-8"],
                Some("application/json; charset=utf-8"),
            ),
            (&["*/*"], Some("application/json")),
            (&["application/*"], Some("application/json")),
            (
                &["application/vnd.acme+json", "*/*"],
                Some("application/vnd.acme+json"),
            ),
            (
                &["text/plain", "application/json"],
                Some("application/json"),
            ),
            (&["text/plain", "*/*"], None),
            (&["application/json", "application/merge-patch+json"], None),
            // Every `+json` key counts, whatever its type.
            (&["application/json", "model/gltf+json"], None),
            // One media type declared twice makes the body unusable.
            (&["application/json", "Application/JSON"], None),
            (
                &[
                    "application/json; charset=UTF-8",
                    "application/json;charset=\"utf-8\"",
                ],
                None,
            ),
        ] {
            assert_eq!(media(keys).elect(None), sent, "{keys:?}");
        }
        // Keys that differ in a parameter are distinct keys.
        let profiles = media(&[
            "application/ld+json; profile=\"https://a.test/P\"",
            "application/ld+json; profile=\"https://a.test/p\"",
        ]);
        assert_eq!(profiles.elect(None), None);
        assert_eq!(
            profiles.elect(Some("application/ld+json; profile=\"https://a.test/p\"")),
            Some("application/ld+json; profile=\"https://a.test/p\"")
        );
    }

    #[test]
    fn media_applies_the_most_specific_declared_key() {
        let declared = media(&["text/plain", "application/*", "*/*"]);
        assert_eq!(
            declared.elect(Some("application/json")),
            Some("application/json")
        );
        assert_eq!(
            declared.elect(Some("application/vnd.acme+json")),
            Some("application/vnd.acme+json")
        );
        // A non-JSON media is the kinds', but this implementation sends JSON only.
        assert!(declared.matches("text/plain"));
        assert_eq!(declared.elect(Some("text/plain")), None);
        // Ranges and malformed media name no concrete type.
        for media in ["*/*", "application/*", "json", ""] {
            assert!(!declared.matches(media), "{media}");
        }
        let json_only = media(&["application/json"]);
        assert!(!json_only.matches("application/xml"));
        assert_eq!(json_only.elect(Some("application/xml")), None);
        assert_eq!(
            json_only.elect(Some("Application/JSON")),
            Some("Application/JSON")
        );
        for keys in [&["text/plain"][..], &["text/*", "application/xml"]] {
            assert!(RequestMedia::from_keys(keys.iter().map(|k| (*k, false))).is_err());
        }
    }

    #[test]
    fn declared_parameters_take_part_in_matching() {
        let declared = media(&["application/json; v=2", "application/*"]);
        // `media` carries the key's parameter, so the more specific key applies.
        assert!(declared.matches("application/json; v=2"));
        // Without it only the range matches.
        assert!(declared.matches("application/json"));
        // A key whose parameter `media` lacks does not match.
        let only = media(&["application/json; v=2"]);
        assert!(!only.matches("application/json"));
        assert!(!only.matches("application/json; v=3"));
        assert!(only.matches("application/json; v=\"2\"; x=1"));
        // `charset` compares ignoring case; other values exactly.
        let charset = media(&["application/json; charset=utf-8"]);
        assert!(charset.matches("application/json; charset=UTF-8"));
        // Two equally specific keys tie, so no body is sent.
        let tied = media(&["application/json; a=1", "application/json; b=2"]);
        assert!(tied.matches("application/json; a=1; b=2"));
        assert_eq!(tied.elect(Some("application/json; a=1; b=2")), None);
        assert_eq!(
            tied.elect(Some("application/json; a=1")),
            Some("application/json; a=1")
        );
    }

    #[test]
    fn a_key_with_boundary_or_one_that_does_not_parse_makes_the_body_unusable() {
        for keys in [
            &["application/json", "multipart/form-data; boundary=x"][..],
            &["application/json", "not a media type"],
        ] {
            assert_eq!(
                media(keys).elect(Some("application/json")),
                None,
                "{keys:?}"
            );
        }
    }

    #[test]
    fn accept_lists_canonical_ranges_in_ascending_order() {
        let accept = |keys: &[&str]| accept(keys.iter().copied());
        assert_eq!(
            accept(&[
                "text/plain",
                "application/problem+json",
                "application/json",
                "TEXT/PLAIN",
                "application/octet-stream",
            ]),
            Ok(Some(
                "application/json, application/octet-stream, application/problem+json, text/plain"
                    .into()
            ))
        );
        assert_eq!(
            accept(&["Text/HTML;Charset=\"UTF-8\";Level=1"]),
            Ok(Some("text/html; charset=utf-8; level=1".into()))
        );
        assert_eq!(
            accept(&["application/json; profile=\"a b\""]),
            Ok(Some("application/json; profile=\"a b\"".into()))
        );
        assert_eq!(accept(&[]), Ok(None));
        for keys in [
            &["application/json; q=0.5"][..],
            &["json"],
            &["a/b\r\nX: y"],
        ] {
            assert_eq!(accept(keys), Err(()), "{keys:?}");
        }
        assert_eq!(
            Media::parse("*/*").map(|m| m.canonical()).as_deref(),
            Some("*/*")
        );
        assert!(Media::parse("*/json").is_none());
    }
}
