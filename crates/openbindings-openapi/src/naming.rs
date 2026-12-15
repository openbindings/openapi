//! Generated operation keys for one enumerated source.
//!
//! Keys are computed over every enumerated operation, including those this
//! implementation cannot represent, so a change in what it supports never moves
//! another operation's key. No key depends on enumeration order.
use std::collections::{BTreeMap, btree_map::Entry};

/// One enumerated operation's naming inputs.
pub(crate) struct Candidate<'a> {
    /// Lowercase method field name.
    pub method: &'a str,
    /// Exact Paths Object key.
    pub path: &'a str,
    /// The Operation Object's `operationId`, when it is a string.
    pub operation_id: Option<&'a str>,
}

/// Why an operation's key is not its `operationId` as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unused {
    /// The `operationId` does not fit the key grammar, so the key is it made to fit.
    Sanitized,
    /// Another operation declares the same `operationId`, so the key is derived.
    Duplicated,
    /// The key the `operationId` gives is another operation's too, so the key is derived,
    /// with a hash.
    Collided,
}
impl Unused {
    /// What a pull's report says, given the `operationId` and the key used.
    pub fn sentence(self, id: &str, key: Option<&str>) -> String {
        let id = crate::stop::quoted(id);
        let key = key.map_or_else(|| "none".to_owned(), crate::stop::quoted);
        match self {
            Self::Sanitized => format!(
                "The operationId {id} falls outside the generator's naming convention, so the operation's key is {key}."
            ),
            Self::Duplicated => format!(
                "Another operation declares the operationId {id} too, so the operation's key is {key}."
            ),
            Self::Collided => format!(
                "The operationId {id} gives a key another operation has, so the operation's key is {key}."
            ),
        }
    }
}

/// One key per candidate, in candidate order, with why it is not the candidate's
/// `operationId` as written, when it has one.
///
/// A unique non-empty `operationId` that fits the OpenBindings key grammar is the key: no
/// other key can take it. Another unique one supplies the key made to fit the grammar;
/// otherwise the method and path derive it. Operations that would share a key with each
/// other or with an exact `operationId` each take their derived key with a path hash
/// suffix: 8 hexadecimal digits, then all 16 for a suffixed key that still collides. A
/// suffixed key that collides even then is `None`; unsuffixed keys are already unique.
pub(crate) fn operation_keys(
    candidates: &[Candidate<'_>],
) -> Vec<(Option<String>, Option<Unused>)> {
    let duplicated = shared(candidates.iter().map(|c| usable(c.operation_id)));
    // Each candidate's key before suffixes, and whether it is an `operationId` as written.
    let mut keys: Vec<(String, bool)> = candidates
        .iter()
        .zip(&duplicated)
        .map(|(c, duplicated)| match usable(c.operation_id) {
            Some(id) if !duplicated => (sanitized(id), sanitized(id) == id),
            _ => (derived_key(c.method, c.path), false),
        })
        .collect();
    let mut unused: Vec<Option<Unused>> = candidates
        .iter()
        .zip(&duplicated)
        .zip(&keys)
        .map(|((c, duplicated), (_, exact))| {
            usable(c.operation_id).and_then(|_| {
                if *duplicated {
                    Some(Unused::Duplicated)
                } else if !exact {
                    Some(Unused::Sanitized)
                } else {
                    None
                }
            })
        })
        .collect();
    // An exact `operationId` keeps its key: only the other keys sharing one are suffixed.
    let shared_keys = shared(keys.iter().map(|(key, _)| Some(key.as_str())));
    let colliding: Vec<bool> = shared_keys
        .iter()
        .zip(&keys)
        .map(|(shared, (_, exact))| *shared && !exact)
        .collect();
    let mut keys: Vec<String> = keys.drain(..).map(|(key, _)| key).collect();
    if !colliding.contains(&true) {
        return keys.into_iter().map(Some).zip(unused).collect();
    }
    for (index, collided) in colliding.iter().enumerate() {
        if *collided && usable(candidates[index].operation_id).is_some() {
            unused[index] = Some(unused[index].map_or(Unused::Collided, |u| match u {
                Unused::Duplicated => Unused::Duplicated,
                _ => Unused::Collided,
            }));
        }
    }
    let suffixed = |c: &Candidate<'_>, digits: usize| {
        let hash = format!(
            "{:016x}",
            fnv1a64(format!("{} {}", c.method, c.path).as_bytes())
        );
        format!("{}_{}", derived_key(c.method, c.path), &hash[..digits])
    };
    for index in (0..keys.len()).filter(|&i| colliding[i]) {
        keys[index] = suffixed(&candidates[index], 8);
    }
    let still = shared(keys.iter().map(|key| Some(key.as_str())));
    for index in (0..keys.len()).filter(|&i| colliding[i] && still[i]) {
        keys[index] = suffixed(&candidates[index], 16);
    }
    let last = shared(keys.iter().map(|key| Some(key.as_str())));
    keys.into_iter()
        .enumerate()
        .map(|(i, key)| (!(colliding[i] && last[i])).then_some(key))
        .zip(unused)
        .collect()
}

/// An `operationId` is usable when it is a non-empty string.
fn usable(id: Option<&str>) -> Option<&str> {
    id.filter(|id| !id.is_empty())
}

/// Generation policy stays stable when the document alphabet expands.
pub(crate) fn portable(name: &str) -> bool {
    !name.is_empty() && !name.starts_with(['.', '-']) && name.chars().all(key_character)
}

/// Later characters in a generated key: `[A-Za-z0-9_.-]`.
fn key_character(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Replace characters outside the key grammar with `_`, and prefix `_` when the
/// result starts with `.` or `-`. A key already matching the grammar is unchanged.
/// Case is never converted.
pub(crate) fn sanitized(id: &str) -> String {
    if portable(id) {
        return id.to_owned();
    }
    let mut key = String::with_capacity(id.len() + 1);
    if id.starts_with(['.', '-']) {
        key.push('_');
    }
    key.extend(id.chars().map(|c| if key_character(c) { c } else { '_' }));
    key
}

/// The lowercase method, then each non-empty path segment's contribution,
/// joined by `_`. A contribution drops template braces, replaces characters
/// outside `[A-Za-z0-9_-]` with `_`, collapses runs of `_` and trims them from
/// both ends; a contribution left empty is omitted.
fn derived_key(method: &str, path: &str) -> String {
    let mut key = String::with_capacity(method.len() + path.len());
    key.push_str(method);
    let mut part = String::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        part.clear();
        for c in segment.chars().filter(|c| !matches!(c, '{' | '}')) {
            let c = if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            };
            if !(c == '_' && part.ends_with('_')) {
                part.push(c);
            }
        }
        let contribution = part.trim_matches('_');
        if !contribution.is_empty() {
            key.push('_');
            key.push_str(contribution);
        }
    }
    key
}

/// Whether each present item equals any other item (exact comparison). Each
/// item is looked up once; absent items are never shared.
fn shared<'a>(items: impl ExactSizeIterator<Item = Option<&'a str>>) -> Vec<bool> {
    let mut first = BTreeMap::new();
    let mut shared = vec![false; items.len()];
    for (index, item) in items.enumerate() {
        let Some(item) = item else { continue };
        match first.entry(item) {
            Entry::Occupied(entry) => {
                shared[*entry.get()] = true;
                shared[index] = true;
            }
            Entry::Vacant(entry) => {
                entry.insert(index);
            }
        }
    }
    shared
}

/// FNV-1a, 64-bit: offset basis 0xcbf29ce484222325, prime 0x100000001b3.
/// Each byte is XORed into the hash, which is then multiplied by the prime.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_matches_published_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn an_exact_unique_operation_id_keeps_its_key_whatever_the_order() {
        let candidates = [
            Candidate {
                method: "post",
                path: "/get/pets",
                operation_id: Some("get_pets"),
            },
            Candidate {
                method: "get",
                path: "/pets",
                operation_id: None,
            },
            Candidate {
                method: "get",
                path: "/a",
                operation_id: Some("get pet"),
            },
            Candidate {
                method: "get",
                path: "/b",
                operation_id: Some("get_pet"),
            },
        ];
        let keys = operation_keys(&candidates);
        let reversed: Vec<_> = candidates
            .iter()
            .rev()
            .map(|c| Candidate { ..*c })
            .collect();
        let mut again = operation_keys(&reversed);
        again.reverse();
        assert_eq!(keys, again);
        // The exact ids keep their keys; the derived and sanitized keys sharing them are
        // suffixed, and the sanitized id says why its key is not the id.
        assert_eq!(keys[0], (Some("get_pets".into()), None));
        assert_eq!(keys[3], (Some("get_pet".into()), None));
        assert!(keys[1].0.as_deref().unwrap().starts_with("get_pets_"));
        assert_eq!(keys[1].1, None);
        assert!(keys[2].0.as_deref().unwrap().starts_with("get_a_"));
        assert_eq!(keys[2].1, Some(Unused::Collided));
    }

    #[test]
    fn derived_keys_omit_contributions_left_empty() {
        assert_eq!(derived_key("get", "/"), "get");
        assert_eq!(derived_key("get", "/{}/x/%%"), "get_x");
        assert_eq!(derived_key("put", "/a__b//_c_/"), "put_a_b_c");
    }
}
