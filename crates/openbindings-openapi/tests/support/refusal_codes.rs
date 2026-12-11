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

fn direct_codes(include_classified: bool) -> BTreeSet<String> {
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
        for rest in ["refused_because(", "Refusal::new("]
            .into_iter()
            .chain(include_classified.then_some("classified("))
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
    codes
}

#[test]
fn the_package_guide_lists_every_refusal_code() {
    let codes = direct_codes(true);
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

/// Each code given as the second argument of a call that a marker starts.
fn second_arguments<'a>(source: &'a str, markers: &[&str]) -> BTreeSet<&'a str> {
    let calls = markers.iter().flat_map(|call| source.split(*call).skip(1));
    calls
        .filter_map(|rest| literal(rest.split_once(',')?.1))
        .filter(|value| code(value))
        .collect()
}

/// Source admission and target preparation forward their reasons through the call driver.
/// Read their producers too, including the security alternative elected by analysis.
fn forwarded_codes() -> BTreeSet<&'static str> {
    let mut codes = BTreeSet::from([
        crate::analysis::TRACE_UNSENDABLE,
        crate::analysis::PARAMETER_REPEATED,
        crate::analysis::TEMPLATE_UNMATCHED,
        crate::analysis::DECLARATION_UNUSABLE,
        crate::pull::MEDIA_EXCLUDED,
    ]);
    for source in [
        include_str!("../../src/analysis.rs"),
        include_str!("../../src/description.rs"),
        include_str!("../../src/form_schema.rs"),
        include_str!("../../src/lib.rs"),
        include_str!("../../src/media.rs"),
        include_str!("../../src/server.rs"),
        include_str!("../../src/yaml.rs"),
    ] {
        let source = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        let markers = ["Error::new(", "stopped(", "admission_failure("];
        codes.extend(second_arguments(source, &markers));
        for marker in [
            "error.code = ",
            "code: ",
            "Err(",
            "map_err(|()| ",
            ": &str = ",
            "over_results(",
            // A profile failure's constructors.
            "explained(",
            "said(",
            "ProfileFailure::with(",
            "unsent(",
        ] {
            codes.extend(
                source
                    .split(marker)
                    .skip(1)
                    .filter_map(literal)
                    .filter(|v| code(v)),
            );
        }
        // Bare branches converted to ProfileFailure, including its struct-update syntax.
        for (at, _) in source.match_indices("\".into()") {
            if let Some((_, value)) = source[..at].rsplit_once('"')
                && code(value)
            {
                codes.insert(value);
            }
        }
    }
    let analysis = include_str!("../../src/analysis.rs");
    let (_, security) = analysis.split_once("fn unusable(security:").unwrap();
    codes.extend(
        security
            .split_once("\n}")
            .unwrap()
            .0
            .lines()
            .filter_map(literal)
            .filter(|v| code(v)),
    );
    codes
}

#[test]
fn every_code_has_a_row() {
    // What a pull leaves out or rejects for its own reasons refuses no call.
    let pull = include_str!("../../src/pull.rs");
    let pull = second_arguments(
        pull,
        &["Error::new(", "self.omit(", "self.omit_with_details("],
    );
    assert!(pull.len() > 4, "{pull:?}");
    let direct = direct_codes(true);
    let codes = direct.iter().map(String::as_str);
    for code in codes.chain(forwarded_codes()).chain(pull) {
        assert_eq!(crate::reason::of(code).code, code);
    }
}

#[test]
fn every_refusal_code_has_a_host_class_or_a_documented_undetermined_cause() {
    use crate::{OpenApiDiagnostic, stop::Refusal, test_reason};
    let fixed = direct_codes(false);
    let direct = direct_codes(true);
    // These direct sites always pass the class of the actual cause. A new plain
    // refused_because call using one of them must still pass the fixed-code check.
    let by_cause = [
        "body-unsendable",
        "parameter-value-unsendable",
        "request-media-unchosen",
        "request-unbuildable",
        "server-unusable",
    ];
    for code in direct.difference(&fixed) {
        assert!(
            by_cause.contains(&code.as_str()),
            "cover the class set at the {code} site"
        );
    }
    let table = include_str!("../../README.md")
        .split_once("| Code | What the message names |")
        .unwrap()
        .1
        .lines()
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .filter_map(|line| line.split('`').nth(1))
        .filter(|code| fixed.contains(*code));
    let forwarded = forwarded_codes();
    // Required content and header parameters carry the class of their declaration.
    // refusal_reasons exercises each cause through the host.
    let parameters = ["content-parameter-unusable", "header-parameter-unusable"];
    assert!(parameters.iter().all(|code| forwarded.contains(code)));
    for code in table.chain(forwarded.into_iter().filter(|c| !parameters.contains(c))) {
        let why = Refusal::new(code, "test".into(), crate::Remedy::input(""));
        let host = OpenApiDiagnostic::from(why);
        test_reason::check_class(host.refusal().unwrap());
        assert_eq!(host.class(), host.refusal().unwrap().class());
    }
}
