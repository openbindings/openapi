//! Check the public span contract wherever a test observes an adapter reason.
use super::{MessageSpan, Refusal};

pub fn refusal_values(why: &Refusal) -> Vec<&str> {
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
