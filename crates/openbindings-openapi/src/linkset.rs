//! OA32-032. Turn the RFC 9264 §4.2 JSON model into one §4.1 field value.
//! The same ASCII bytes serve as a header or body. No context URI is inferred.
use crate::content::{ValueProblem, past};
use openbindings::JsonRef;
use std::borrow::Cow;

fn invalid() -> ValueProblem {
    "the value cannot be written as an RFC 9264 link set (OA32-032)".into()
}

fn text<'a>(value: JsonRef<'a>) -> Result<Cow<'a, str>, ValueProblem> {
    value.as_str().ok_or_else(invalid)
}

fn reference<'a>(value: JsonRef<'a>) -> Result<Cow<'a, str>, ValueProblem> {
    let uri = text(value)?;
    fluent_uri::UriRef::parse(&*uri).map_err(|_| invalid())?;
    Ok(uri)
}

fn relation(name: &str) -> bool {
    (name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-')))
        || fluent_uri::Uri::parse(name).is_ok()
}

struct Writer {
    result: String,
    budget: usize,
    limit: (&'static str, usize),
}
impl Writer {
    fn push(&mut self, s: &str) -> Result<(), ValueProblem> {
        self.budget = self
            .budget
            .checked_sub(s.len())
            .ok_or_else(|| past(self.limit.0, self.limit.1))?;
        self.result.push_str(s);
        Ok(())
    }

    fn quoted(&mut self, value: &str) -> Result<(), ValueProblem> {
        self.push("\"")?;
        let mut start = 0;
        for (i, c) in value.bytes().enumerate() {
            match c {
                b'"' | b'\\' => {
                    self.push(&value[start..i])?;
                    self.push("\\")?;
                    start = i;
                }
                0x20..=0x7e => (),
                _ => return Err(invalid()),
            }
        }
        self.push(&value[start..])?;
        self.push("\"")
    }

    fn international(&mut self, item: JsonRef<'_>) -> Result<(), ValueProblem> {
        if item
            .members()
            .ok_or_else(invalid)?
            .any(|m| !matches!(m.name.as_str().as_deref(), Some("value" | "language")))
        {
            return Err(invalid());
        }
        let value = text(item.get("value").ok_or_else(invalid)?)?;
        self.push("UTF-8'")?;
        if let Some(tag) = item.get("language") {
            let tag = text(tag)?;
            if !language(&tag) {
                return Err(invalid());
            }
            self.push(&tag)?;
        }
        self.push("'")?;
        // RFC 8187 ext-value. Even a literal percent must be encoded.
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
                self.push(std::str::from_utf8(&[b]).unwrap())?;
            } else {
                self.push(
                    std::str::from_utf8(&[
                        b'%',
                        HEX[usize::from(b >> 4)],
                        HEX[usize::from(b & 15)],
                    ])
                    .unwrap(),
                )?;
            }
        }
        Ok(())
    }

    fn attribute(&mut self, name: &str, value: JsonRef<'_>) -> Result<(), ValueProblem> {
        // RFC 8288 parameter names compare without regard to ASCII case.
        // Do not let an extension impersonate another context or relation.
        if !crate::analysis::token(name)
            || [
                "rel", "rev", "anchor", "href", "title", "media", "type", "hreflang", "title*",
            ]
            .iter()
            .any(|reserved| {
                name.eq_ignore_ascii_case(reserved)
                    && (name != *reserved || matches!(*reserved, "rel" | "rev" | "anchor" | "href"))
            })
        {
            return Err(invalid());
        }
        let mut emit = |v| {
            self.push("; ")?;
            self.push(name)?;
            self.push("=")?;
            if name.ends_with('*') {
                return self.international(v);
            }
            let s = text(v)?;
            if (name == "hreflang" && !language(&s))
                || (name == "type" && !crate::media::Media::parse(&s).is_some_and(|m| m.concrete()))
            {
                return Err(invalid());
            }
            self.quoted(&s)
        };
        if matches!(name, "media" | "type" | "title") {
            return emit(value);
        }
        let mut values = value.elements().ok_or_else(invalid)?;
        emit(values.next().ok_or_else(invalid)?)?;
        for v in values {
            if name == "title*" {
                return Err(invalid());
            }
            emit(v)?;
        }
        Ok(())
    }

    fn link(
        &mut self,
        anchor: Option<&str>,
        rel: &str,
        target: JsonRef<'_>,
    ) -> Result<(), ValueProblem> {
        let href = reference(target.get("href").ok_or_else(invalid)?)?;
        if !self.result.is_empty() {
            self.push(", ")?;
        }
        self.push("<")?;
        self.push(&href)?;
        self.push(">; rel=")?;
        self.quoted(rel)?;
        if let Some(anchor) = anchor {
            self.push("; anchor=")?;
            self.quoted(anchor)?;
        }
        for a in target.members().ok_or_else(invalid)? {
            let name = a.name.as_str().ok_or_else(invalid)?;
            if name != "href" {
                self.attribute(&name, a.value)?;
            }
        }
        Ok(())
    }
}

// Borrow the tag and verify RFC 5646 syntax without normalizing its
// spelling or looking up registered subtags.
fn language(s: &str) -> bool {
    oxilangtag::LanguageTag::parse(s).is_ok()
}

pub(crate) fn write(
    value: JsonRef<'_>,
    budget: usize,
    limit: (&'static str, usize),
) -> Result<String, ValueProblem> {
    let mut out = Writer {
        result: String::new(),
        budget,
        limit,
    };
    if value.members().ok_or_else(invalid)?.count() != 1 {
        return Err(invalid());
    }
    let contexts = value
        .get("linkset")
        .and_then(|v| v.elements())
        .ok_or_else(invalid)?;
    for context in contexts {
        let anchor = context.get("anchor").map(reference).transpose()?;
        let before = out.result.len();
        for group in context.members().ok_or_else(invalid)? {
            let name = group.name.as_str().ok_or_else(invalid)?;
            if name == "anchor" {
                continue;
            }
            if !relation(&name) {
                return Err(invalid());
            }
            let mut targets = group.value.elements().ok_or_else(invalid)?;
            out.link(
                anchor.as_deref(),
                &name,
                targets.next().ok_or_else(invalid)?,
            )?;
            for target in targets {
                out.link(anchor.as_deref(), &name, target)?;
            }
        }
        if out.result.len() == before {
            return Err(invalid());
        }
    }
    if out.result.is_empty() {
        return Err(invalid());
    }
    Ok(out.result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn render(s: &str, bytes: usize) -> Result<String, ValueProblem> {
        write(
            openbindings::JsonValue::parse(s).unwrap().view(),
            bytes,
            ("limits.body_bytes", bytes),
        )
    }
    #[test]
    fn targets_extensions_quoting_and_limits() {
        let model = r#"{"linkset":[{"anchor":"/a","next":[{"href":"","hreflang":["en","de"],"title":"a\"b\\c","title*":[{"language":"de","value":"nächstes %"}],"type":"text/html","x":["a","b"]},{"href":"foo"}]},{"https://rel.example/x":[{"href":"a#here"}]}]}"#;
        let want = r#"<>; rel="next"; anchor="/a"; hreflang="en"; hreflang="de"; title="a\"b\\c"; title*=UTF-8'de'n%C3%A4chstes%20%25; type="text/html"; x="a"; x="b", <foo>; rel="next"; anchor="/a", <a#here>; rel="https://rel.example/x""#;
        assert_eq!(render(model, want.len()).unwrap(), want);
        assert_eq!(
            render(model, want.len() - 1).unwrap_err().limit,
            Some("limits.body_bytes")
        );
    }
    #[test]
    fn malformed_or_lossy_links_cannot_be_sent() {
        for bad in [
            r#"{"linkset":[]}"#,
            r#"{"linkset":[{}]}"#,
            r#"{"linkset":[{"next":[]}]}"#,
            r#"{"linkset":[{"bad rel":[{"href":"a#"}]}]}"#,
            r#"{"linkset":[{"anchor":"<a>","next":[{"href":""}]}]}"#,
        ] {
            assert!(render(bad, 1000).is_err(), "{bad}");
        }
        for bad in [
            r#"{}"#,
            r#"{"href":"abc>"}"#,
            r#"{"href":"x%ZZ"}"#,
            r#"{"href":null}"#,
            r#"{"href":"","title":"a\r\nX:y"}"#,
            r#"{"href":"","REl":["prev"]}"#,
            r#"{"href":"","title*":[{"value":"foo","language":"en'"}]}"#,
            r#"{"href":"","href*":"a"}"#,
            r#"{"href":"","type":"*/*"}"#,
            r#"{"href":"","empty":[]}"#,
        ] {
            let model = format!(r#"{{"linkset":[{{"next":[{{"href":""}},{bad}]}}]}}"#);
            assert!(render(&model, 1000).is_err(), "{bad}");
        }
    }
}
