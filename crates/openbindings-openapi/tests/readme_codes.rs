//! The package guide's table of refusal codes lists every code the source refuses a call
//! with, and nothing else: each code a refusal names as a literal or through a constant, and
//! each binding data reason, read from `src/`. A target's profile reason and a source check's
//! code, which a refusal also carries, are listed with pull's reports and source checks.
use std::collections::BTreeSet;

/// Whether `text` is a refusal code: lowercase words joined by `-`.
fn code(text: &str) -> bool {
    text.contains('-')
        && !text.starts_with('-')
        && !text.ends_with('-')
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The string literal at the start of `text`, after whitespace, if one is there.
fn literal(text: &str) -> Option<&str> {
    let text = text.trim_start().strip_prefix('"')?;
    Some(&text[..text.find('"')?])
}

/// The identifier at the start of `text`, after whitespace and any path, if one is there.
fn identifier(text: &str) -> &str {
    let text = text.trim_start();
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(text.len());
    text[..end].rsplit("::").next().unwrap_or("")
}

#[test]
fn the_package_guide_lists_every_refusal_code() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut sources = Vec::new();
    let mut pending = vec![std::path::PathBuf::from(dir)];
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                sources.push(std::fs::read_to_string(path).unwrap());
            }
        }
    }
    // Each string constant naming a code, by its name.
    let mut constants = std::collections::BTreeMap::new();
    for text in &sources {
        for (at, _) in text.match_indices("const ") {
            let rest = &text[at + "const ".len()..];
            let name = identifier(rest).trim_end_matches(':');
            if let Some(value) = rest
                .find("&str =")
                .filter(|end| *end < 64)
                .and_then(|end| literal(&rest[end + "&str =".len()..]))
                .filter(|v| code(v))
            {
                constants.insert(name.to_owned(), value.to_owned());
            }
        }
    }
    let mut codes = BTreeSet::new();
    for text in &sources {
        // `refused_because(<code>, ...)`, the code a literal or a constant.
        for rest in ["refused_because(", "classified(", "Refusal::new("]
            .into_iter()
            .flat_map(|prefix| text.split(prefix).skip(1))
        {
            match literal(rest) {
                Some(value) if code(value) => {
                    codes.insert(value.to_owned());
                }
                Some(_) => {}
                None => {
                    if let Some(value) = constants.get(identifier(rest)) {
                        codes.insert(value.clone());
                    }
                }
            }
        }
        // Binding data's reasons: `BindingData::unusable_because`'s `Some(("<code>", ...))`
        // and `Unacted::reason`'s `=> "<code>"`.
        if text.contains("pub(crate) enum Unacted") {
            for marker in ["Some((", "=> "] {
                for (at, _) in text.match_indices(marker) {
                    if let Some(value) = literal(&text[at + marker.len()..]).filter(|v| code(v)) {
                        codes.insert(value.to_owned());
                    }
                }
            }
        }
    }
    let readme =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md")).unwrap();
    let start = readme.find("| Code | What the message names |").unwrap();
    let table: BTreeSet<String> = readme[start..]
        .lines()
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .filter_map(|line| line.split('`').nth(1).map(str::to_owned))
        .collect();
    assert!(codes.len() > 40, "{codes:?}");
    let missing: Vec<_> = codes.difference(&table).collect();
    let extra: Vec<_> = table.difference(&codes).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the package guide's table lacks {missing:?} and lists {extra:?}, which no refusal names"
    );
}
