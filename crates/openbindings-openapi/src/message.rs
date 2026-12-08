//! A call-time reason. Only static strings may enter its fixed text.
use std::fmt;

/// One part of a displayed OpenAPI reason, in sentence order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum MessageSpan {
    /// Adapter wording. This text is always static.
    Fixed(&'static str),
    /// A formatted value in the sentence, in UTF-8 byte offsets.
    Value {
        /// First byte.
        start: usize,
        /// First byte after the value.
        end: usize,
    },
}

#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Message {
    text: String,
    spans: Vec<MessageSpan>,
}

impl From<&'static str> for Message {
    fn from(text: &'static str) -> Self {
        Self {
            text: text.into(),
            spans: vec![MessageSpan::Fixed(text)],
        }
    }
}

impl Message {
    pub fn fixed(mut self, text: &'static str) -> Self {
        self.push_str(text);
        self
    }

    pub fn value(mut self, value: impl fmt::Display) -> Self {
        use fmt::Write;
        let start = self.text.len();
        write!(self.text, "{value}").expect("writing to a String");
        self.spans.push(MessageSpan::Value {
            start,
            end: self.text.len(),
        });
        self
    }

    pub fn part(mut self, part: &Self) -> Self {
        self.push(part);
        self
    }

    pub fn push(&mut self, part: &Self) {
        let offset = self.text.len();
        self.text.push_str(&part.text);
        self.spans.extend(part.spans.iter().map(|span| match *span {
            MessageSpan::Fixed(_) => *span,
            MessageSpan::Value { start, end } => MessageSpan::Value {
                start: offset + start,
                end: offset + end,
            },
        }));
    }

    pub fn push_str(&mut self, fixed: &'static str) {
        self.text.push_str(fixed);
        self.spans.push(MessageSpan::Fixed(fixed));
    }

    pub fn join(parts: impl IntoIterator<Item = Self>, separator: &'static str) -> Self {
        let mut parts = parts.into_iter();
        let Some(mut message) = parts.next() else {
            return Self::default();
        };
        for part in parts {
            message.push_str(separator);
            message.push(&part);
        }
        message
    }

    pub fn list(values: impl IntoIterator<Item = String>, separator: &'static str) -> Self {
        Self::join(
            values.into_iter().map(|value| Self::default().value(value)),
            separator,
        )
    }

    pub fn spans(&self) -> &[MessageSpan] {
        &self.spans
    }
}

impl std::ops::Deref for Message {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<Message> for String {
    fn from(message: Message) -> Self {
        message.text
    }
}
