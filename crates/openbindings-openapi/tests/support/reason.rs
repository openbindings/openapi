//! Check the public span contract wherever a test observes an adapter reason.
use super::{MessageSpan, Refusal};

// These codes can carry an undetermined cause. A limit, a bad supplied value and a
// defective declaration have different refusal classes. Check identified causes in
// their own tests, even for a code on this list.
pub const UNCLASSED: &[&str] = &[
    "resource-admission",
    "graph-admission", // The client's remaining admission diagnoses.
    "operation-description-unavailable", // A declaration the client could not describe.
    "request-unbuildable", // A client preparation diagnosis without a kind-specific cause.
    "server-profile-unimplemented", // Different classes across effective servers.
];

pub fn check_class(why: &Refusal) {
    // A form schema the client cannot diagnose may affect the whole body or,
    // under 3.0, just the member whose writer reads the unresolved reference.
    let unread_schema = why.code() == "body-unsendable"
        && why.message_spans().is_some_and(|spans| {
            spans.iter().any(|span| {
                matches!(
                    span,
                    MessageSpan::Fixed(
                        "its Media Type schema is one this implementation does not read"
                            | "its schema holds a reference that does not resolve here"
                            | " needs a resource the source did not supply (OA31-016, OA31-020)."
                    )
                )
            })
        });
    // Several distinct field encoding failures arrive with the same
    // client reason. The exact cause and hence the class can be unknown.
    let query_encoding = why.code() == "body-unsendable"
        && why.remedy().kind() == "implementation"
        && why.remedy().target() == "whole-query field encoding"
        && why.message_spans().is_some_and(|spans| {
            matches!(
                spans.first(),
                Some(MessageSpan::Fixed(
                    "This client cannot encode the whole-query member "
                ))
            )
        });
    assert!(
        why.class().is_some() || UNCLASSED.contains(&why.code()) || unread_schema || query_encoding,
        "unclassed refusal: {why}"
    );
}

pub fn refusal_values(why: &Refusal) -> Vec<&str> {
    check_class(why);
    values(why.message().unwrap(), why.message_spans().unwrap())
}

/// Whether a value is a bare word, which only the adapter's own wording puts in a sentence: what
/// a caller or a description gives is quoted, holds more than letters, or is one of these. Only the
/// scheme of a `Location` can be any word: the server's answer chose it, so it stays a value.
fn own_word(value: &str) -> bool {
    const GIVEN: &[&str] = &[
        "get", "put", "post", "delete", "options", "head", "patch", "trace", // Methods.
        "true", "false", "null", // JSON as written.
        "ftp", "file", // A URL's scheme.
    ];
    value.len() > 1
        && value.bytes().all(|byte| byte.is_ascii_alphabetic())
        && !GIVEN.contains(&value.to_ascii_lowercase().as_str())
}

pub fn values<'a>(text: &'a str, spans: &[MessageSpan]) -> Vec<&'a str> {
    let mut cursor = 0;
    let mut values = Vec::new();
    let mut before = "";
    for span in spans {
        if let MessageSpan::Fixed(words) = *span {
            let fixed: &'static str = words;
            assert_eq!(text.get(cursor..cursor + fixed.len()), Some(fixed));
            cursor += fixed.len();
            before = fixed;
        } else if let MessageSpan::Value { start, end } = *span {
            assert_eq!(cursor, start);
            let value = text.get(start..end).expect("UTF-8 value range");
            let answered = before.ends_with("Location uses the ");
            assert!(
                answered || !own_word(value),
                "{value:?} is given as a value in: {text}"
            );
            values.push(value);
            cursor = end;
        } else {
            panic!("unexamined message span");
        }
    }
    assert_eq!(cursor, text.len());
    values
}
