//! A call-time reason. Only static strings may enter its fixed text.
use std::fmt;

/// One part of a displayed OpenAPI reason, in sentence order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Message {
    text: String,
    spans: Vec<MessageSpan>,
}

/// A message written as one sentence, such as `message!("The server {:?} is unusable.", url)`.
/// Each `{}` takes the next value, or the next message with its own words and values, and
/// each `{:?}` the next text quoted as a JSON string.
macro_rules! message {
    ($template:expr, $($part:expr),+ $(,)?) => {{
        const TEMPLATE: &str = $template;
        const { assert!($crate::message::holes(TEMPLATE) == [$(stringify!($part)),+].len()) };
        $crate::message::Message::filled(TEMPLATE, &[$(&$part),+])
    }};
}

/// How many values a template takes. No other use of `{` compiles.
pub(crate) const fn holes(template: &str) -> usize {
    let (mut rest, mut count) = (template.as_bytes(), 0);
    while let [first, after @ ..] = rest {
        rest = after;
        if *first == b'{' {
            assert!(matches!(after, [b'}', ..] | [b':', b'?', b'}', ..]));
            count += 1;
        }
    }
    count
}

/// What a message's template takes.
pub(crate) trait Part {
    fn add(&self, to: &mut Message, quoted: bool);
}
impl Part for str {
    fn add(&self, to: &mut Message, quoted: bool) {
        let shown = crate::needs::display_value(self);
        if quoted {
            to.push_value(&crate::stop::quoted(&shown));
        } else {
            to.push_value(&shown);
        }
    }
}
macro_rules! texts {
    ($($text:ty),+) => {
        $(impl Part for $text {
            fn add(&self, to: &mut Message, quoted: bool) {
                str::add(self, to, quoted);
            }
        })+
    };
}
texts!(String, std::borrow::Cow<'_, str>);
macro_rules! values {
    ($($value:ty),+) => {
        $(impl Part for $value {
            fn add(&self, to: &mut Message, quoted: bool) {
                if quoted {
                    to.push_value(&crate::stop::quoted(&self.to_string()));
                } else {
                    to.push_value(&self);
                }
            }
        })+
    };
}
values!(usize, u16, crate::Diagnostic);
impl Part for Message {
    fn add(&self, to: &mut Message, _: bool) {
        to.push(self);
    }
}
impl<T: Part + ?Sized> Part for &T {
    fn add(&self, to: &mut Message, quoted: bool) {
        (**self).add(to, quoted);
    }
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
    pub fn filled(template: &'static str, parts: &[&dyn Part]) -> Self {
        let mut message = Self::default();
        let mut rest = template;
        for part in parts {
            let (words, hole) = rest.split_once('{').unwrap_or((rest, "}"));
            let (quoted, after) = hole.split_once('}').unwrap_or_default();
            message.push_str(words);
            part.add(&mut message, quoted == ":?");
            rest = after;
        }
        message.push_str(rest);
        message
    }

    /// A word that OpenAPI defines, a parameter's location or a style, as fixed text wherever
    /// the caller took it from. A value here would lose letters when a host hides a credential
    /// that is as short as one of them. Any other text stays a value.
    pub fn word(text: &str) -> Self {
        const WORDS: [&str; 15] = [
            "path",
            "query",
            "querystring",
            "header",
            "cookie",
            "body",
            crate::binding::FORM_DATA,
            crate::binding::FILE_NAMES,
            "form",
            "simple",
            "label",
            "matrix",
            "spaceDelimited",
            "pipeDelimited",
            "deepObject",
        ];
        match WORDS.into_iter().find(|word| *word == text) {
            Some(word) => word.into(),
            None => Self::default().value(text),
        }
    }

    pub fn fixed(mut self, text: &'static str) -> Self {
        self.push_str(text);
        self
    }

    pub fn value(mut self, value: impl fmt::Display) -> Self {
        self.push_value(&value);
        self
    }

    fn push_value(&mut self, value: &dyn fmt::Display) {
        use fmt::Write;
        let start = self.text.len();
        write!(self.text, "{value}").expect("writing to a String");
        self.spans.push(MessageSpan::Value {
            start,
            end: self.text.len(),
        });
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

    /// The first `length` bytes.
    pub fn until(&self, length: usize) -> Self {
        let mut kept = Self::default();
        for span in &self.spans {
            let room = length.saturating_sub(kept.text.len());
            match *span {
                MessageSpan::Fixed(text) => kept.push_str(&text[..text.len().min(room)]),
                MessageSpan::Value { .. } if room == 0 => {}
                MessageSpan::Value { start, end } => {
                    kept = kept.value(&self.text[start..end.min(start + room)]);
                }
            }
        }
        kept
    }

    pub fn push_str(&mut self, fixed: &'static str) {
        if fixed.is_empty() {
            return;
        }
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

    /// `names` quoted, the first five and how many more.
    pub fn list(names: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut names = names.into_iter();
        let shown = names.by_ref().take(5);
        let shown = Self::join(shown.map(|name| message!("{:?}", name.as_ref())), ", ");
        match names.count() {
            0 => shown,
            more => message!("{} and {} more", shown, more),
        }
    }

    pub fn mask_values(&mut self, sensitive: impl Fn(&str) -> bool) {
        let mut safe = Self::default();
        for span in &self.spans {
            match *span {
                MessageSpan::Fixed(text) => safe.push_str(text),
                MessageSpan::Value { start, end } => {
                    let text = &self.text[start..end];
                    safe = safe.value(if sensitive(text) { "[redacted]" } else { text });
                }
            }
        }
        *self = safe;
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
