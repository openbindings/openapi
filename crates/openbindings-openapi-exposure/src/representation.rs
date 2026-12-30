//! A complete request or response value at one address.
use crate::{Undeclared, shape::keywords, text::uncounted};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dynamic_openapi_client::inspect::MediaType;
use openbindings::{JsonLimits, JsonRef, JsonValue};

/// How a whole operation value travels in an HTTP body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Representation {
    /// JSON text, the default.
    Json,
    /// A string carried as UTF-8 text.
    Text,
    /// A canonical Base64 string in the OBI, carried as raw octets in HTTP.
    Binary,
}

impl Representation {
    pub(crate) fn media(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Text => "text/plain; charset=utf-8",
            Self::Binary => "application/octet-stream",
        }
    }

    pub(crate) fn accepts(self, media: &MediaType) -> bool {
        match self {
            Self::Json => media.essence() == self.media(),
            Self::Text => {
                media.essence() == "text/plain" && media.parameters().eq([("charset", "utf-8")])
            }
            Self::Binary => media.essence() == self.media() && media.parameters().next().is_none(),
        }
    }

    /// A Base64 length or pattern constrains the encoded text. Copying it to a raw
    /// octet stream would constrain a different representation.
    pub(crate) fn check(self, schema: Option<JsonRef<'_>>) -> Result<(), &'static str> {
        if self == Self::Json {
            return Ok(());
        }
        let schema = schema
            .filter(|s| s.get("type").and_then(|it| it.as_str()).as_deref() == Some("string"))
            .ok_or("this representation needs an explicit string schema")?;
        if self == Self::Binary {
            if schema
                .get("contentEncoding")
                .and_then(|v| v.as_str())
                .as_deref()
                != Some("base64")
                || keywords(schema).any(|key| !matches!(key.as_str(), "type" | "contentEncoding"))
            {
                return Err(
                    "raw bytes need a string schema with contentEncoding base64 and no other keywords",
                );
            }
        } else if keywords(schema).any(|key| {
            !matches!(
                key.as_str(),
                "type"
                    | "title"
                    | "description"
                    | "minLength"
                    | "maxLength"
                    | "pattern"
                    | "enum"
                    | "const"
            )
        }) {
            return Err("this text mapping needs an inline string schema with simple constraints");
        }
        Ok(())
    }

    pub(crate) fn read(self, body: &[u8], limits: JsonLimits) -> Result<JsonValue, String> {
        let large = || "the value exceeds the input limits".to_owned();
        if body.len() > limits.max_bytes {
            return Err(large());
        }
        match self {
            Self::Text => {
                let text = std::str::from_utf8(body).map_err(|_| "the body is not UTF-8")?;
                JsonValue::string_with_limits(text, uncounted(limits)).map_err(|_| large())
            }
            Self::Binary => {
                // Base64 is longer than the bytes, and has to have a length at all.
                base64::encoded_len(body.len(), true).ok_or_else(large)?;
                let text = STANDARD.encode(body);
                JsonValue::string_with_limits(&text, uncounted(limits)).map_err(|_| large())
            }
            Self::Json => JsonValue::parse_with_limits(body, limits)
                .map_err(|why| format!("the body cannot be read: {why}")),
        }
    }

    pub(crate) fn write(self, value: &JsonValue) -> Result<Vec<u8>, Undeclared> {
        if self == Self::Json {
            return Ok(value.bytes().into_owned());
        }
        if self == Self::Binary
            && let Some(bytes) = value.view().native_octets()
        {
            return Ok(bytes.to_vec());
        }
        let text = value
            .view()
            .as_str()
            .ok_or_else(|| Undeclared("the result needs a string".into()))?;
        if self == Self::Binary {
            return STANDARD
                .decode(text.as_bytes())
                .map_err(|_| Undeclared("the result needs canonical Base64".into()));
        }
        // OA31-121 removes a single leading signature when reading text. Protect a
        // leading U+FEFF that belongs to the value by supplying that signature.
        let mut bytes = Vec::new();
        if text.starts_with('\u{feff}') {
            bytes.extend_from_slice("\u{feff}".as_bytes());
        }
        bytes.extend_from_slice(text.as_bytes());
        Ok(bytes)
    }
}
