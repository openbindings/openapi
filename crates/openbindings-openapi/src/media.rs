//! Request media: which media type a body is sent as.
//!
//! A binding's `media` names a concrete media type; the applicable declared key is the
//! most specific one matching it: the same type and subtype, else `type/*`, else `*/*`.
//! Without `media`, a single concrete declared key is used, a single `*/*` or
//! `application/*` resolves to `application/json`, and among several keys exactly one
//! concrete JSON type (`application/json` or any `+json` subtype) is used. Otherwise a
//! body cannot be sent. Types and subtypes compare ignoring ASCII case and parameters take
//! no part, so two declared keys with one type and subtype make the request body unusable.
//! This implementation sends JSON media only.
use dynamic_openapi_client::inspect::RequestBodyDescription;
use std::collections::BTreeSet;

/// A media type or range's type and subtype, lowercase, from its text.
fn essence(media: &str) -> Option<(String, String)> {
    let head = media.split_once(';').map_or(media, |(head, _)| head);
    let (kind, subtype) = head.trim_matches([' ', '\t']).split_once('/')?;
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    (token(kind) && token(subtype))
        .then(|| (kind.to_ascii_lowercase(), subtype.to_ascii_lowercase()))
}
/// Whether a concrete type and subtype is a JSON media type under the kinds.
fn json(kind: &str, subtype: &str) -> bool {
    (kind == "application" && subtype == "json") || subtype.ends_with("+json")
}

/// One declared key: as written, and its type and subtype.
struct Key {
    written: String,
    kind: String,
    subtype: String,
}
impl Key {
    fn concrete(&self) -> bool {
        self.kind != "*" && self.subtype != "*"
    }
}

/// A declared request body's media keys.
pub(crate) struct RequestMedia {
    keys: Vec<Key>,
    /// Two keys share a type and subtype, so no body can be sent.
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
        let mut keys = Vec::with_capacity(declared.len());
        let mut seen = BTreeSet::new();
        let mut unusable = false;
        let mut sendable = false;
        for (written, encoded) in declared {
            // The client admitted every key as a media type or range.
            let Some((kind, subtype)) = essence(written) else {
                return Err("request-media-unimplemented");
            };
            let key = Key {
                written: written.to_owned(),
                kind,
                subtype,
            };
            let sends_json = json(&key.kind, &key.subtype)
                || (key.subtype == "*" && matches!(key.kind.as_str(), "*" | "application"));
            if sends_json && encoded {
                return Err("request-encoding-unimplemented");
            }
            sendable |= sends_json;
            unusable |= !seen.insert((key.kind.clone(), key.subtype.clone()));
            keys.push(key);
        }
        if !sendable {
            return Err("request-media-unimplemented");
        }
        Ok(Self { keys, unusable })
    }
    pub fn retained_bytes(&self) -> usize {
        self.keys.iter().fold(0usize, |n, key| {
            n.saturating_add(key.written.len() + key.kind.len() + key.subtype.len() + 64)
        })
    }
    /// The most specific declared key matching a concrete media type, if any.
    fn applicable(&self, kind: &str, subtype: &str) -> Option<&Key> {
        let matching = |k: &&Key| {
            (k.kind == "*" || k.kind == kind) && (k.subtype == "*" || k.subtype == subtype)
        };
        self.keys
            .iter()
            .filter(matching)
            .max_by_key(|k| u8::from(k.kind != "*") + u8::from(k.subtype != "*"))
    }
    /// Whether a binding's `media`, a concrete media type, matches a declared key. A binding
    /// whose `media` matches none is unusable.
    pub fn matches(&self, media: &str) -> bool {
        essence(media).is_some_and(|(kind, subtype)| {
            kind != "*" && subtype != "*" && self.applicable(&kind, &subtype).is_some()
        })
    }
    /// The `Content-Type` a body is sent with, from the binding's `media` when it names
    /// one, or `None` when no body can be sent: the declarations decide nothing, the request
    /// body is unusable, or the media is not JSON, the only media this implementation sends.
    pub fn elect<'a>(&'a self, media: Option<&'a str>) -> Option<&'a str> {
        if self.unusable {
            return None;
        }
        let sent = match media {
            Some(media) => {
                self.matches(media).then_some(())?;
                media.trim_matches([' ', '\t'])
            }
            None => match self.keys.as_slice() {
                [only] if only.concrete() => only.written.trim_matches([' ', '\t']),
                [only]
                    if only.subtype == "*" && matches!(only.kind.as_str(), "*" | "application") =>
                {
                    "application/json"
                }
                [_] => return None,
                keys => {
                    let mut concrete = keys
                        .iter()
                        .filter(|k| k.concrete() && json(&k.kind, &k.subtype));
                    let one = concrete.next()?;
                    if concrete.next().is_some() {
                        return None;
                    }
                    one.written.trim_matches([' ', '\t'])
                }
            },
        };
        let (kind, subtype) = essence(sent)?;
        json(&kind, &subtype).then_some(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::RequestMedia;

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
            // One type and subtype declared twice makes the body unusable.
            (&["application/json", "Application/JSON"], None),
            (
                &[
                    "application/ld+json; profile=\"https://a.test/P\"",
                    "application/ld+json; profile=\"https://a.test/p\"",
                ],
                None,
            ),
        ] {
            assert_eq!(media(keys).elect(None), sent, "{keys:?}");
        }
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
}
