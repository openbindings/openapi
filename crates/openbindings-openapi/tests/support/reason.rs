//! Check the public span contract wherever a test observes an adapter reason.
use super::{MessageSpan, Refusal};

// These codes can carry an undetermined cause. A limit, a bad supplied value and a
// defective declaration have different OA31-135 classes. Check identified causes in
// their own tests, even for a code on this list.
pub const UNCLASSED: &[&str] = &[
    "resource-admission",
    "graph-admission", // The client's remaining admission diagnoses.
    "operation-description-unavailable", // A declaration the client could not describe.
    "request-unbuildable", // A client preparation diagnosis without a kind-specific cause.
    "server-profile-unimplemented", // Different causes across servers, or a brace default.
    "server-unusable", // The selected server's brace default.
];

pub fn check_class(why: &Refusal) {
    assert!(
        why.class().is_some() || UNCLASSED.contains(&why.code()),
        "unclassed refusal: {why}"
    );
}

pub fn refusal_values(why: &Refusal) -> Vec<&str> {
    check_class(why);
    values(why.message().unwrap(), why.message_spans().unwrap())
}

pub fn values<'a>(text: &'a str, spans: &[MessageSpan]) -> Vec<&'a str> {
    let mut cursor = 0;
    let mut values = Vec::new();
    for span in spans {
        if let MessageSpan::Fixed(words) = *span {
            let fixed: &'static str = words;
            assert_eq!(text.get(cursor..cursor + fixed.len()), Some(fixed));
            cursor += fixed.len();
        } else if let MessageSpan::Value { start, end } = *span {
            assert_eq!(cursor, start);
            values.push(text.get(start..end).expect("UTF-8 value range"));
            cursor = end;
        } else {
            panic!("unexamined message span");
        }
    }
    assert_eq!(cursor, text.len());
    values
}
