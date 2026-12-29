//! A Swagger 2.0 target's `Content-Type` header parameter and the field this adapter
//! generates for a request body (OA20-031). The generated field satisfies the parameter, a
//! required one included, and must respect its applicable constraints. A value given for the
//! parameter must name the generated type, and never chooses one. Without a body the value is
//! an ordinary header's. So nothing here selects, rewrites or labels a media type: a generated
//! field that violates a declaration refuses the request before transport.
//!
//! The structural checks decide type, enum and lengths. A string pattern
//! applies to the actual field, including any added charset or boundary.
//! A pattern outside the bounded matcher is an implementation limitation.
//! A default constrains nothing and format does not select a media type.
use crate::{
    Message, Remedy,
    media::{Media, Row},
    stop::{Stop, classified},
};
use dynamic_openapi_client::exact::Value;

/// What a client-framed multipart field adds after the chosen media type.
const BOUNDARY: &str = "; boundary=";
/// The field, as a header parameter's name compares.
pub(crate) const FIELD: &str = "content-type";

/// The effective header parameter named `Content-Type`, compared ignoring ASCII
/// case, of a Swagger 2.0 target, as the client's effective parameter list resolves it.
pub(crate) struct Declared {
    /// Its declared spelling.
    name: String,
    /// Its resolved Parameter Object.
    declaration: Value,
    /// Where the effective `consumes` is declared, when it is.
    consumes: Option<String>,
    pub required: bool,
}

/// Whether `a` and `b` name one media type here: as declared keys compare (OA31-034,
/// OA31-035), once a multipart `boundary`, the `charset` of a JSON type, and a `charset=utf-8`
/// that the content could add are set aside (OA20-031).
fn same(a: &str, b: &str) -> bool {
    let named = |text: &str| Media::parse(text).filter(|m| m.concrete() && m.client_reads());
    let (Some(a), Some(b)) = (named(a), named(b)) else {
        return false;
    };
    let kept = |media: &Media| {
        let (multipart, json) = (media.kind() == "multipart", media.row() == Row::Json);
        let labelled = crate::content::labels_utf8(media);
        let kept = media.parameters().filter(|(name, value)| match *name {
            "boundary" => !multipart,
            "charset" => !json && !(labelled && *value == "utf-8"),
            _ => true,
        });
        (kept.map(|(name, value)| (name.to_owned(), value.to_owned()))).collect::<Vec<_>>()
    };
    a.essence() == b.essence() && kept(&a) == kept(&b)
}

/// The `Content-Type` a body goes with, as far as this adapter knows it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Generated<'a> {
    /// Exactly this field value.
    Exact(&'a str),
    /// This media type followed by `; boundary=` and a nonempty boundary the client chooses
    /// as it frames the parts.
    Framed(&'a str),
}
impl Generated<'_> {
    fn shown(self) -> String {
        match self {
            Self::Exact(value) => value.to_owned(),
            Self::Framed(media) => format!("{media}{BOUNDARY}<boundary>"),
        }
    }
}

/// A string `enum` entry, shown in place rather than copied.
struct Entry(Value);
impl AsRef<str> for Entry {
    fn as_ref(&self) -> &str {
        self.0.as_str().unwrap_or_default()
    }
}

/// A keyword the generated field provably fails: where it is declared, and what it holds.
pub(crate) struct Conflict {
    pointer: String,
    said: Message,
}

/// Whether a value given for the parameter names the type `sent`.
fn names(given: openbindings::JsonRef<'_>, sent: &str) -> bool {
    given.as_str().is_some_and(|given| same(&given, sent))
}

/// Only use syntax with the same meaning in ECMA-262 and the Rust matcher.
/// The field is a single ASCII line. No flags, assertions other than ^ and $,
/// character sets, counted repeats, backreferences, or engine-specific escapes.
/// Bound compilation and matching separately. None never authorizes sending.
fn compile_pattern(pattern: &str) -> Option<regex::Regex> {
    if pattern.len() > 512 || !pattern.is_ascii() {
        return None;
    }
    let mut rest = pattern.as_bytes().iter().copied().peekable();
    while let Some(byte) = rest.next() {
        match byte {
            b'\\' => {
                if !br"^$\.*+?()[]{}|/".contains(&rest.next()?) {
                    return None;
                }
            }
            b'[' | b']' | b'{' | b'}' => return None,
            b'(' if rest.peek() == Some(&b'?') => return None,
            _ => {}
        }
    }
    if !jsonschema_regex::is_valid_ecma_regex(pattern) {
        return None;
    }
    regex::RegexBuilder::new(pattern)
        .nest_limit(64)
        .size_limit(256 * 1024)
        .dfa_size_limit(256 * 1024)
        .build()
        .ok()
}

fn matches_field(expression: &regex::Regex, field: &str) -> Option<bool> {
    if field.len() > 16384 || !field.is_ascii() || field.contains(['\r', '\n']) {
        return None;
    }
    Some(expression.is_match(field))
}

fn unsupported_pattern() -> Stop {
    classified(
        "body-unsendable",
        Message::from(
            "This implementation cannot check the Swagger Content-Type parameter's pattern against the generated field. The request was not sent.",
        ),
        crate::RefusalClass::NotSupported,
        Remedy::implementation("Swagger Content-Type pattern"),
    )
}

impl Declared {
    /// A suggested change of media must be consistent with the header left
    /// in place. An unevaluated constraint cannot establish that it is.
    /// This is only advice. It does not change the checks used for dispatch.
    pub(crate) fn permits_text_advice(
        &self,
        given: Option<openbindings::JsonRef<'_>>,
        media: &str,
    ) -> bool {
        let d = &self.declaration;
        d.get("type")
            .is_some_and(|ty| ty.as_str() == Some("string"))
            && d.get("pattern").is_none()
            && d.get("format").is_none()
            && given.is_none_or(|value| names(value, media))
            && self.judge(Generated::Exact(media)).is_none()
    }

    pub(crate) fn read(
        name: &str,
        declaration: Value,
        consumes: Option<String>,
        required: bool,
    ) -> Self {
        Self {
            name: name.to_owned(),
            declaration,
            consumes,
            required,
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        64 + self.name.len() + self.consumes.as_ref().map_or(0, String::len)
    }

    /// The first keyword `generated` provably fails, or `None` when none is proven. A
    /// `Framed` field is proven only by what every boundary leaves true; otherwise its exact
    /// value is judged once the client has framed it.
    pub(crate) fn judge(&self, generated: Generated<'_>) -> Option<Conflict> {
        let d = &self.declaration;
        let at = |keyword: &str| format!("{}/{keyword}", d.location().pointer);
        // An exact field is itself; a framed one is its prefix and at least one character.
        let (media, shortest, longest) = match generated {
            Generated::Exact(value) => {
                let length = value.chars().count();
                (value, length, Some(length))
            }
            Generated::Framed(media) => {
                let length = media.chars().count() + BOUNDARY.len() + 1;
                (media, length, None)
            }
        };
        // Every media type holds a `/`, which no number or boolean text holds. The string
        // keywords below constrain only a string: under an array, another type or a malformed
        // one, an entry or a length is not the field's, so nothing more is proven.
        match d.get("type").as_ref().map(Value::as_str) {
            Some(Some(ty @ ("number" | "integer" | "boolean"))) => {
                return Some(Conflict {
                    pointer: at("type"),
                    said: message!("declares type {:?}, whose values are no media type", ty),
                });
            }
            None | Some(Some("string")) => {}
            Some(_) => return None,
        }
        if let Some(listed) = d.get("enum")
            && let Some(mut entries) = listed.elements().filter(|entries| entries.len() > 0)
            && !entries.any(|entry| entry.as_str().is_some_and(|entry| same(entry, media)))
        {
            let strings = listed.elements().into_iter().flatten();
            let mut strings = strings
                .filter(|e| e.as_str().is_some())
                .map(Entry)
                .peekable();
            let said = if strings.peek().is_none() {
                Message::from("declares an enum that holds no string")
            } else {
                message!("admits only {}", Message::list(strings))
            };
            return Some(Conflict {
                pointer: at("enum"),
                said,
            });
        }
        let bound = |keyword: &str| {
            let n = d.get(keyword)?.number()?.to_u64().ok()?;
            Some(usize::try_from(n).unwrap_or(usize::MAX))
        };
        if let Some(maximum) = bound("maxLength")
            && shortest > maximum
        {
            return Some(Conflict {
                pointer: at("maxLength"),
                said: message!("admits at most {} characters", maximum),
            });
        }
        if let Some(minimum) = bound("minLength")
            && longest.is_some_and(|length| length < minimum)
        {
            return Some(Conflict {
                pointer: at("minLength"),
                said: message!("needs at least {} characters", minimum),
            });
        }
        None
    }

    // Whether this implementation can evaluate the declaration does not
    // depend on the eventual charset, multipart boundary or credentials.
    fn pattern(&self) -> Result<Option<regex::Regex>, Stop> {
        let d = &self.declaration;
        let Some(pattern) = d.get("pattern") else {
            return Ok(None);
        };
        if !d
            .get("type")
            .is_some_and(|ty| ty.as_str() == Some("string"))
        {
            return Err(unsupported_pattern());
        }
        pattern
            .as_str()
            .and_then(compile_pattern)
            .map(Some)
            .ok_or_else(unsupported_pattern)
    }

    fn check_field(&self, generated: Generated<'_>) -> Result<Option<Conflict>, Stop> {
        if let Some(conflict) = self.judge(generated) {
            return Ok(Some(conflict));
        }
        let Some(pattern) = self.pattern()? else {
            return Ok(None);
        };
        let Generated::Exact(field) = generated else {
            return Ok(None);
        };
        let d = &self.declaration;
        let matched = matches_field(&pattern, field).ok_or_else(unsupported_pattern)?;
        Ok((!matched).then(|| Conflict {
            pointer: format!("{}/pattern", d.location().pointer),
            said: Message::from("requires a pattern that the generated field does not match"),
        }))
    }

    /// What a refusal or a pull note says of `conflict` with `generated`: the field, the
    /// declarations that give it, and the parameter's keyword. `media` is the binding's;
    /// `keys` the declared request media types.
    fn explain(
        &self,
        conflict: &Conflict,
        generated: Generated<'_>,
        media: Option<&str>,
        keys: Message,
    ) -> Message {
        let source = match (media, &self.consumes) {
            (Some(media), Some(consumes)) => message!(
                "which the binding's media {:?} selects from the effective consumes {} at {:?}",
                media,
                keys,
                consumes
            ),
            (Some(media), None) => message!("which the binding's media {:?} names", media),
            (None, Some(consumes)) => message!(
                "which the effective consumes {} at {:?} gives",
                keys,
                consumes
            ),
            (None, None) => message!("which the request media {} give", keys),
        };
        if conflict.pointer.ends_with("/pattern") {
            return message!(
                "For this body and media choice, the generated Content-Type {:?}, {}, does not match the pattern for header parameter {:?} at {:?}. Check the field that the selected media and body produce against this constraint (OA20-031).",
                generated.shown(),
                source,
                &self.name,
                &conflict.pointer
            );
        }
        message!(
            "The request body would be sent with the Content-Type {:?}, {}, but the header parameter {:?} at {:?} {}, so the two declarations cannot both be respected. The parameter chooses no format, and no other type is sent.",
            generated.shown(),
            source,
            &self.name,
            self.declaration.location().pointer,
            &conflict.said
        )
    }

    /// The refusal of a value given for the parameter that names another type than `sent`.
    fn other(&self, sent: &str, remedy: Remedy) -> Stop {
        classified(
            "parameter-unsendable",
            message!(
                "The header parameter {:?} is given a value that does not name {:?}, the media type the request body is sent with. The parameter does not choose that type, and only one Content-Type is sent (OA20-031). Give it that type, or leave it out.",
                &self.name,
                sent
            ),
            crate::RefusalClass::CannotBeSent,
            remedy.stated(),
        )
    }

    /// The refusal of a request whose generated field `conflict` rules out. An optional body
    /// can still be left out.
    pub(crate) fn refusal(
        &self,
        conflict: &Conflict,
        generated: Generated<'_>,
        media: Option<&str>,
        keys: Message,
        body_required: bool,
    ) -> Stop {
        let mut message = self.explain(conflict, generated, media, keys);
        if conflict.pointer.ends_with("/pattern") {
            return classified(
                "body-unsendable",
                message,
                crate::RefusalClass::CannotBeSent,
                Remedy::description(conflict.pointer.clone()).stated(),
            );
        }
        message.push(&Message::from(if body_required {
            " Change either declaration."
        } else {
            " Leave the body out, or change either declaration."
        }));
        classified(
            "body-unsendable",
            message,
            crate::RefusalClass::CannotBeSent,
            Remedy::description(conflict.pointer.clone()),
        )
    }

    /// The conflict a body under the elected `sent` meets whatever the body holds, as a pull
    /// note says it, or `None` unless it is proven. Unlabelled text gains a `charset` with
    /// non-ASCII content, so its field depends on the input and nothing is foreseen.
    pub(crate) fn note(
        &self,
        sent: &str,
        media: Option<&str>,
        keys: Message,
    ) -> Option<(String, Remedy)> {
        let generated = foreseeable(sent)?;
        let conflict = self.check_field(generated).ok()??;
        let message = self.explain(&conflict, generated, media, keys);
        let message = message.fixed(" A call that sends a body through this binding refuses.");
        if conflict.pointer.ends_with("/pattern") {
            return Some((
                message.into(),
                Remedy::description(conflict.pointer).stated(),
            ));
        }
        Some((message.into(), Remedy::description(conflict.pointer)))
    }
}

/// The field a body under the elected `sent` goes with when no input can change it.
pub(crate) fn foreseeable(sent: &str) -> Option<Generated<'_>> {
    let media = crate::media::Media::parse(sent)?;
    if media.kind() == "multipart" {
        Some(Generated::Framed(sent))
    } else if crate::content::unlabelled_utf8(&media) {
        None
    } else {
        Some(Generated::Exact(sent))
    }
}

/// Check the field a call generates for its body, `generated`, before any context is read:
/// against the target's `Content-Type` parameter, when it declares one, as no 3.x target does,
/// and against the value `native` gives it, which is not sent beside the field. Returns
/// whether the client's framing leaves the exact field to be judged after preparation
/// ([`after_framing`]).
pub(crate) fn before_context(
    profile: &crate::analysis::Profile,
    generated: Generated<'_>,
    media: Option<&str>,
    native: &crate::request::Native<'_>,
) -> Result<bool, Stop> {
    let Some(declared) = &profile.content_type else {
        return Ok(false);
    };
    let (Generated::Exact(sent) | Generated::Framed(sent)) = generated;
    if let Some(given) = native.header(FIELD)
        && !names(given, sent)
    {
        return Err(declared.other(sent, native.parameter_remedy("header", Some(FIELD))));
    }
    if let Some(conflict) = declared.check_field(generated)? {
        let keys = profile.body.as_ref().map(|b| b.keys()).unwrap_or_default();
        return Err(declared.refusal(&conflict, generated, media, keys, profile.body_required));
    }
    Ok(matches!(generated, Generated::Framed(_)) || declared.declaration.get("pattern").is_some())
}

/// Judge the exact field a client-framed body carries in `prepared`, which is not yet sent.
pub(crate) fn after_framing(
    profile: &crate::analysis::Profile,
    prepared: &dynamic_openapi_client::transport::PreparedRequest,
    media: Option<&str>,
) -> Result<(), Stop> {
    let Some(declared) = &profile.content_type else {
        return Ok(());
    };
    let field = prepared
        .headers()
        .iter()
        .find(|h| h.name().eq_ignore_ascii_case("content-type"))
        .and_then(|h| std::str::from_utf8(h.value()).ok());
    if field.is_none() && declared.declaration.get("pattern").is_some() {
        return Err(unsupported_pattern());
    }
    if let Some(value) = field
        && let Some(conflict) = declared.check_field(Generated::Exact(value))?
    {
        let keys = profile.body.as_ref().map(|b| b.keys()).unwrap_or_default();
        return Err(declared.refusal(
            &conflict,
            Generated::Exact(value),
            media,
            keys,
            profile.body_required,
        ));
    }
    Ok(())
}

/// The refusal every call of a binding meets when the body every call sends, a required one
/// or one the member map gives as a constant, has a field foreseen to conflict, or the map's
/// constant for the parameter names another type. No input helps: a value given for the
/// parameter changes no field. `None` whenever that is not known without input.
pub(crate) fn foreseen(
    profile: &crate::analysis::Profile,
    data: &crate::binding::BindingData<'_>,
) -> Option<Stop> {
    use crate::binding::Slot;
    let declared = profile.content_type.as_ref()?;
    let constant = data
        .input
        .and_then(|map| Slot::read(map.get("body")?, true))
        .is_some_and(|slot| matches!(slot, Slot::Const(_)));
    if !profile.body_required && !constant {
        return None;
    }
    let body = profile.body.as_ref()?;
    let media = data.media.as_deref();
    // A call refuses an excluded or unwritable media type before it judges the field.
    if body.excluded_choice(media).is_some() {
        return None;
    }
    let (sent, _) = body.elect(media)?;
    crate::media::Media::parse(sent).filter(crate::media::Media::client_reads)?;
    let mut slots = (data.input)
        .and_then(|map| map.get("header")?.members())
        .into_iter()
        .flatten();
    if let Some(slot) =
        slots.find(|slot| (slot.name.as_str()).is_some_and(|name| name.eq_ignore_ascii_case(FIELD)))
        && let Some(Slot::Const(given)) = Slot::read(slot.value, false)
        && !names(given, sent)
    {
        let name = slot.name.as_str().unwrap_or_default();
        let at = format!("/input/header/{}", crate::request::pointer_token(&name));
        return Some(declared.other(sent, Remedy::binding_data(at)));
    }
    let Some(generated) = foreseeable(sent) else {
        return declared.pattern().err();
    };
    let conflict = match declared.check_field(generated) {
        Ok(value) => value?,
        Err(stop) => return Some(stop),
    };
    let required = profile.body_required;
    Some(declared.refusal(&conflict, generated, media, body.keys(), required))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, analysis};
    use openbindings::JsonValue;

    #[test]
    fn string_patterns_use_the_actual_header_value() {
        fn text_pattern(pattern: &str, field: &str) -> Option<bool> {
            matches_field(&compile_pattern(pattern)?, field)
        }
        let text = "text/plain; charset=utf-8";
        for (pattern, expected) in [
            ("plain", Some(true)),
            ("^plain", Some(false)),
            ("^text/plain$", Some(false)),
            ("^TEXT", Some(false)),
            ("^text/plain; charset=utf-8$", Some(true)),
            (r"^text\/plain", Some(true)),
            (r"\Atext", None),
            (r"(?i)^text", None),
            ("(?=text)", None),
            ("[tx]", None),
            (r"^(text|application)/.*$", Some(true)),
        ] {
            assert_eq!(text_pattern(pattern, text), expected, "{pattern}");
        }
        assert_eq!(
            text_pattern(r"problem\+json$", "application/problem+json"),
            Some(true)
        );
        assert_eq!(text_pattern(".", &"a".repeat(16385)), None);
        assert_eq!(text_pattern(&".".repeat(513), text), None);
        let multipart = declared(r#"{"type":"string","pattern":"; boundary=abc$"}"#);
        assert!(matches!(
            multipart.check_field(Generated::Framed("multipart/form-data")),
            Ok(None)
        ));
        assert!(matches!(
            multipart.check_field(Generated::Exact("multipart/form-data; boundary=abc")),
            Ok(None)
        ));
        assert!(matches!(
            multipart.check_field(Generated::Exact("multipart/form-data; boundary=xyz")),
            Ok(Some(_))
        ));
    }

    fn declared(parameter: &str) -> Declared {
        let value = Value::parse(parameter, dynamic_openapi_client::Limits::default()).unwrap();
        Declared::read("Content-Type", value, Some("/consumes".into()), false)
    }

    fn keyword(declared: &Declared, generated: Generated<'_>) -> Option<String> {
        let conflict = declared.judge(generated)?;
        Some(conflict.pointer.rsplit('/').next().unwrap().to_owned())
    }

    #[test]
    fn only_provable_keywords_rule_out_a_generated_field() {
        let json = Generated::Exact("application/json");
        let tar = declared(r#"{"in":"header","type":"string","enum":["application/x-tar"]}"#);
        assert_eq!(keyword(&tar, json).as_deref(), Some("enum"));
        assert!(tar.judge(Generated::Exact("application/x-tar")).is_none());
        // Entries compare as media types (OA20-031).
        let spelled = declared(r#"{"type":"string","enum":["Application/JSON"]}"#);
        assert!(spelled.judge(json).is_none());
        // A default alone is no enum, and pattern and format are not evaluated.
        for unproven in [
            r#"{"type":"string","default":"application/x-tar"}"#,
            r#"{"type":"string","pattern":"^application/x-tar$"}"#,
            r#"{"type":"string","format":"date"}"#,
            r#"{"type":"string","enum":"application/x-tar"}"#,
            r#"{"type":"string","enum":[]}"#,
            r#"{"type":"string","maxLength":-1}"#,
            r#"{"type":"string","maxLength":16,"minLength":16}"#,
        ] {
            assert!(declared(unproven).judge(json).is_none(), "{unproven}");
        }
        let short = declared(r#"{"type":"string","maxLength":15}"#);
        assert_eq!(keyword(&short, json).as_deref(), Some("maxLength"));
        let long = declared(r#"{"type":"string","minLength":17}"#);
        assert_eq!(keyword(&long, json).as_deref(), Some("minLength"));
        for ty in ["integer", "number", "boolean"] {
            let typed = declared(&format!(r#"{{"type":"{ty}"}}"#));
            assert_eq!(keyword(&typed, json).as_deref(), Some("type"), "{ty}");
        }
        let numbers = declared(r#"{"type":"string","enum":[1,null]}"#);
        let conflict = numbers.judge(json).unwrap();
        assert!(conflict.said.to_string().contains("no string"));
    }

    /// OA20-031: a multipart boundary, a JSON type's charset and a `charset=utf-8` the
    /// content could add are set aside; everything else compares as declared keys do.
    #[test]
    fn a_type_is_compared_without_what_the_content_adds() {
        for (a, b, expected) in [
            ("application/json", "Application/JSON; charset=latin1", true),
            ("application/json", "application/json; profile=x", false),
            ("application/a+json; v=1", "application/a+json; v=1", true),
            ("application/a+json; v=1", "application/a+json; v=2", false),
            ("text/plain", "text/plain; charset=UTF-8", true),
            ("text/plain", "text/plain; charset=latin1", false),
            ("text/xml", "text/xml; charset=\"utf-8\"", true),
            ("text/csv", "text/csv; charset=utf-8", false),
            (
                "multipart/form-data",
                "multipart/form-data; boundary=x",
                true,
            ),
            ("multipart/form-data", "multipart/mixed", false),
            ("application/x; boundary=x", "application/x", false),
            ("application/json", "application/*", false),
            ("application/json", "", false),
            ("application/json", "json", false),
        ] {
            assert_eq!(same(a, b), expected, "{a} and {b}");
            assert_eq!(same(b, a), expected, "{b} and {a}");
        }
    }

    #[test]
    fn string_keywords_decide_nothing_under_another_declared_type() {
        let json = Generated::Exact("application/json");
        let framed = Generated::Framed("multipart/form-data");
        // A csv array of one string item admits the field as a singleton.
        let array = r#"{"type":"array","items":{"type":"string"},"collectionFormat":"csv"}"#;
        for keywords in [
            r#""enum":[["application/json"]]"#,
            r#""enum":["application/x-tar"]"#,
            r#""maxLength":1"#,
            r#""minLength":500"#,
        ] {
            let array = format!("{},{keywords}}}", array.strip_suffix('}').unwrap());
            for generated in [json, framed] {
                assert!(declared(&array).judge(generated).is_none(), "{array}");
            }
        }
        // A type that is no string, or no type name, proves nothing either.
        for unproven in [
            r#"{"type":"file","enum":["application/x-tar"]}"#,
            r#"{"type":"object","maxLength":1}"#,
            r#"{"type":["string"],"enum":["application/x-tar"]}"#,
            r#"{"type":"String","maxLength":1}"#,
            r#"{"type":1,"minLength":500}"#,
            r#"{"type":null,"enum":[1]}"#,
        ] {
            assert!(declared(unproven).judge(json).is_none(), "{unproven}");
        }
        // A number, integer or boolean still rules a media type out whatever else it holds.
        let typed = declared(r#"{"type":"integer","enum":["application/json"]}"#);
        assert_eq!(keyword(&typed, json).as_deref(), Some("type"));
    }

    #[test]
    fn a_client_boundary_counts_for_lengths_alone() {
        let framed = Generated::Framed("multipart/form-data");
        // A boundary, listed or written, is no part of the type compared (OA20-031).
        for listed in ["multipart/form-data", "multipart/form-data; boundary=x"] {
            let listed = declared(&format!(r#"{{"type":"string","enum":["{listed}"]}}"#));
            assert!(listed.judge(framed).is_none());
            let written = Generated::Exact("multipart/form-data; boundary=y");
            assert!(listed.judge(written).is_none());
        }
        let mixed = declared(r#"{"type":"string","enum":["multipart/mixed"]}"#);
        assert_eq!(keyword(&mixed, framed).as_deref(), Some("enum"));
        // The 30 characters before the boundary and one boundary character pass 30, and
        // a boundary may still fit 31.
        let short = declared(r#"{"type":"string","maxLength":30}"#);
        assert_eq!(keyword(&short, framed).as_deref(), Some("maxLength"));
        assert!(
            declared(r#"{"type":"string","maxLength":31}"#)
                .judge(framed)
                .is_none()
        );
        assert!(
            declared(r#"{"type":"string","minLength":500}"#)
                .judge(framed)
                .is_none()
        );
        assert!(foreseeable("text/plain").is_none());
        assert!(matches!(
            foreseeable("text/plain; charset=utf-8"),
            Some(Generated::Exact(_))
        ));
    }

    #[test]
    fn the_refusal_names_both_declarations_and_keeps_an_optional_body_omissible() {
        let tar = declared(r#"{"type":"string","enum":["application/x-tar"]}"#);
        let generated = Generated::Exact("application/json");
        let conflict = tar.judge(generated).unwrap();
        let keys = Message::list(["application/json"]);
        let Stop::Refused(refusal) = tar.refusal(&conflict, generated, None, keys, false) else {
            panic!("a refusal");
        };
        assert_eq!(refusal.code(), "body-unsendable");
        assert_eq!(refusal.class(), Some(crate::RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().target(), "/enum");
        let said = refusal.sentence().to_string();
        for part in [
            "\"application/json\"",
            "\"/consumes\"",
            "\"Content-Type\"",
            "\"application/x-tar\"",
            "Leave the body out",
        ] {
            assert!(said.contains(part), "{said}");
        }
        // Media the binding names explicitly still points at the consumes it selects from.
        let keys = Message::list(["application/json"]);
        let explicit = Some("application/json");
        let Stop::Refused(refusal) = tar.refusal(&conflict, generated, explicit, keys, true) else {
            panic!("a refusal");
        };
        let said = refusal.sentence().to_string();
        for part in [
            "binding's media \"application/json\"",
            "\"/consumes\"",
            "Change either",
        ] {
            assert!(said.contains(part), "{said}");
        }
    }

    #[test]
    fn a_body_every_call_sends_is_foreseen_whatever_its_slots() {
        use serde_json_compat::json;
        let header = json!({"in": "header", "name": "Content-Type", "type": "string",
            "enum": ["application/x-tar"]});
        // Whether the body is required, the binding's input, and whether every call refuses.
        let cases = [
            (true, None, true),
            (true, Some(json!({"body": "b"})), true),
            (
                true,
                Some(json!({"body": "b", "header": {"Content-Type": "c"}})),
                true,
            ),
            (false, None, false),
            (false, Some(json!({"body": "b"})), false),
            (false, Some(json!({"body": {"const": {"a": 1}}})), true),
            (
                false,
                Some(json!({"body": {"const": null}, "header": {"content-type": "c"}})),
                true,
            ),
        ];
        for (index, (required, input, refused)) in cases.into_iter().enumerate() {
            let body = json!({"in": "body", "name": "b", "required": required, "schema": {}});
            let prepared = swagger(json!([body, header]), json!([]));
            let (_, unit) = prepared.unit("/a", "post").unwrap();
            let profile = unit.profile.as_ref().unwrap();
            let mut binding = json!({"path": "/a", "method": "post", "media": "application/json"});
            if let Some(input) = input {
                binding
                    .as_object_mut()
                    .unwrap()
                    .insert("input".into(), input);
            }
            let binding = JsonValue::parse(binding.to_string()).unwrap();
            let data = crate::binding::BindingData::read(binding.view())
                .ok()
                .unwrap();
            let found = foreseen(profile, &data);
            assert_eq!(found.is_some(), refused, "case {index}");
            if let Some(Stop::Refused(refusal)) = found {
                assert_eq!(refusal.code(), "body-unsendable", "case {index}");
                let said = refusal.sentence().to_string();
                assert!(said.contains("consumes"), "case {index}: {said}");
            }
        }
    }

    fn swagger(
        parameters: serde_json_compat::Value,
        path: serde_json_compat::Value,
    ) -> analysis::Prepared {
        let document = serde_json_compat::json!({
            "swagger": "2.0",
            "info": {"title": "T", "version": "1"},
            "host": "a.test",
            "consumes": ["application/json"],
            "paths": {"/a": {
                "parameters": path,
                "post": {
                    "parameters": parameters,
                    "responses": {"204": {"description": "empty"}}
                }
            }}
        });
        let source =
            JsonValue::parse(serde_json_compat::json!({"document": document}).to_string()).unwrap();
        analysis::prepare(
            Kind::Swagger20,
            &source,
            &crate::Options::default(),
            &openbindings_invocation::CancellationToken::new(),
            &dynamic_openapi_client::Cancellation::default(),
        )
        .unwrap()
    }

    #[test]
    fn the_effective_declaration_is_read_whatever_its_case_or_level() {
        use serde_json_compat::json;
        let body = json!({"in": "body", "name": "b", "required": false, "schema": {}});
        let header = |name: &str, extra: serde_json_compat::Value| {
            let mut declared = json!({"in": "header", "name": name, "type": "string"});
            declared
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            declared
        };
        let tar = header("content-TYPE", json!({"enum": ["application/x-tar"]}));
        let own = header("Content-Type", json!({"enum": ["application/json"]}));
        let required = header("Content-Type", json!({"required": true}));
        let query = json!({"in": "query", "name": "Content-Type", "type": "string", "enum": ["x"]});
        // The body fills a required one, so the target only lacks a value without a body.
        let prepared = swagger(json!([body.clone(), required]), json!([]));
        let (_, unit) = prepared.unit("/a", "post").unwrap();
        let profile = unit.profile.as_ref().unwrap();
        assert!(profile.content_type.as_ref().unwrap().required);
        assert_eq!(profile.required().count(), 0);
        // The operation's parameters, the Path Item's, and the keyword a JSON body breaks.
        let cases = [
            // Inherited from the Path Item, in another case.
            (json!([body]), json!([tar]), Some("enum")),
            // The operation's overrides the Path Item's whatever its case.
            (json!([body, own]), json!([tar]), None),
            // A query parameter of that name is another parameter.
            (json!([body, query]), json!([]), None),
        ];
        let generated = Generated::Exact("application/json");
        for (index, (operation, path, expected)) in cases.into_iter().enumerate() {
            let prepared = swagger(operation, path);
            let (_, unit) = prepared.unit("/a", "post").unwrap();
            let profile = unit.profile.as_ref().unwrap();
            assert_eq!(profile.content_type.is_some(), index < 2, "case {index}");
            let found = profile
                .content_type
                .as_ref()
                .and_then(|d| keyword(d, generated));
            assert_eq!(found.as_deref(), expected, "case {index}");
            let map = JsonValue::parse(r#"{"header":{}}"#).unwrap();
            let limits = crate::Options::default().limits;
            let native = crate::request::mapped(map.view(), None, &limits)
                .ok()
                .unwrap();
            assert_eq!(
                before_context(profile, generated, None, &native).is_err(),
                expected.is_some(),
                "case {index}"
            );
            assert!(profile.unsendable.is_empty(), "case {index}");
        }
    }

    #[test]
    fn headers_differing_only_in_case_are_never_last_wins() {
        use serde_json_compat::json;
        let body = json!({"in": "body", "name": "b", "required": false, "schema": {}});
        let tar = json!({"in": "header", "name": "Content-Type", "type": "string",
            "enum": ["application/x-tar"]});
        let own = json!({"in": "header", "name": "content-type", "type": "string",
            "enum": ["application/json"]});
        let required = json!({"in": "header", "name": "CONTENT-TYPE", "type": "string",
            "required": true});
        // The client refuses both spellings in one list, in either order or at either level.
        for (operation, path) in [
            (json!([body.clone(), tar.clone(), own.clone()]), json!([])),
            (json!([body.clone(), own.clone(), tar.clone()]), json!([])),
            (json!([body.clone()]), json!([tar.clone(), own])),
        ] {
            let prepared = swagger(operation, path);
            let (_, unit) = prepared.unit("/a", "post").unwrap();
            assert!(unit.profile.is_err());
        }
        // An operation's required one replaces a Path Item's optional one and its enum.
        let prepared = swagger(json!([body, required]), json!([tar]));
        let (_, unit) = prepared.unit("/a", "post").unwrap();
        let declared = unit
            .profile
            .as_ref()
            .unwrap()
            .content_type
            .as_ref()
            .unwrap();
        assert!(declared.required);
        assert!(
            declared
                .judge(Generated::Exact("application/json"))
                .is_none()
        );
    }

    #[test]
    fn a_three_x_target_holds_no_declaration() {
        let document = serde_json_compat::json!({
            "openapi": "3.1.2",
            "info": {"title": "T", "version": "1"},
            "servers": [{"url": "https://a.test"}],
            "paths": {"/a": {"post": {
                "parameters": [{"in": "header", "name": "Content-Type", "schema": {"enum": ["application/x-tar"]}}],
                "requestBody": {"content": {"application/json": {}}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let source =
            JsonValue::parse(serde_json_compat::json!({"document": document}).to_string()).unwrap();
        let prepared = analysis::prepare(
            Kind::OpenApi31,
            &source,
            &crate::Options::default(),
            &openbindings_invocation::CancellationToken::new(),
            &dynamic_openapi_client::Cancellation::default(),
        )
        .unwrap();
        let (_, unit) = prepared.unit("/a", "post").unwrap();
        assert!(unit.profile.as_ref().unwrap().content_type.is_none());
    }
}
