//! The logins that a source asks for, as far as they touch what is read here.
use super::routes::chain;
use crate::{parameters::Key, text::decoded};
use serde_json::Value;
use std::collections::BTreeSet;

/// The Security Scheme Object that a requirement names. Nothing is fetched.
fn scheme<'a>(root: &'a Value, key: &str) -> Result<&'a Value, &'static str> {
    let named = &root["components"]["securitySchemes"];
    let raw = if let Some(scheme) = named.get(key) {
        scheme
    } else {
        let pointer = key.strip_prefix('#').and_then(decoded);
        let pointer = pointer.ok_or("it stands outside this source")?;
        root.pointer(&pointer)
            .ok_or("its reference leads nowhere")?
    };
    match chain(root, raw) {
        (_, Some(why)) => Err(why),
        (found, None) => Ok(found.last().copied().expect("starts with one")),
    }
}

/// Why the whole Cookie header is not read where something else can add to it. The header's own
/// text can hold a cookie of the same name, so nobody can take the two apart (OA31-072).
pub(super) fn adds_a_pair(what: &str) -> String {
    format!(
        "{what}, which can add a pair to the mapped Cookie header, so the original input is ambiguous"
    )
}

/// The API keys that are no part of the input, and what the author should know of them.
#[derive(Default)]
pub(super) struct Keys {
    pub query: Vec<Key>,
    pub cookies: Vec<Key>,
    pub headers: Vec<Key>,
    /// The scheme whose key in a header is the whole Cookie field.
    pub whole_cookie: Option<String>,
    pub notes: Vec<String>,
}

/// The API keys that a caller can put into the query, and what the author should know.
///
/// A sender can leave out even a required parameter, and let an elected API key supply it
/// (OA31-098). The request then no longer says which of the two it was. Any other key in the
/// query adds a pair (OA31-069) that is handed to the host. Keys in a header or a cookie are no
/// pair of it, and are read only to refuse one that is there twice. A scheme that cannot be
/// read could be any key, also one for a mapped parameter. `mapped` has the location and the
/// name of each of those outside the path, and a header name in lower case. `unusable` has the
/// names in the query that no key can have here, with the reason.
pub(super) fn keys(
    root: &Value,
    security: &Value,
    mapped: &BTreeSet<(&'static str, String)>,
    unusable: impl Fn(&str) -> Option<String>,
    names_are_references: bool,
) -> Result<Keys, String> {
    let (mut found, mut notes) = (Keys::default(), Vec::new());
    let schemes = &root["components"]["securitySchemes"];
    for alternative in security.as_array().ok_or("invalid security requirements")? {
        let required = alternative
            .as_object()
            .ok_or("invalid security requirement")?;
        // A 3.1 alternative with an unknown scheme cannot be elected.
        let unknown = |key: &&String| !names_are_references && schemes.get(key.as_str()).is_none();
        if let Some(key) = required.keys().find(unknown) {
            notes.push(format!(
                "no caller can use the alternative of the security with {key}, as the source has no scheme of that name"
            ));
            continue;
        }
        for key in required.keys() {
            let scheme = match scheme(root, key) {
                Ok(scheme) => scheme,
                Err(why) if mapped.is_empty() => {
                    notes.push(format!(
                        "the security scheme {key} cannot be read ({why}). If it is an API key in the query, a call signed with it is refused here"
                    ));
                    continue;
                }
                Err(why) => {
                    let names: Vec<_> = mapped
                        .iter()
                        .map(|(at, name)| format!("{name} in the {at}"))
                        .collect();
                    return Err(format!(
                        "the security scheme {key} cannot be read ({why}). It could be an API key that also supplies {}. Put the scheme into this source",
                        names.join(" or ")
                    ));
                }
            };
            if scheme["type"] != "apiKey" {
                continue;
            }
            // OA31-023: a defective key only makes its own alternatives unusable.
            let (Some(at), Some(name)) = (scheme["in"].as_str(), scheme["name"].as_str()) else {
                continue;
            };
            let takes = |place: &str, name: &str| {
                mapped
                    .iter()
                    .any(|(at, other)| *at == place && other == name)
            };
            // OA31-072 joins cookie pairs to the same field, after any
            // value supplied by the header parameter itself.
            if at == "cookie" && takes("header", "cookie") {
                let key = format!("the security scheme {key} is a cookie API key");
                return Err(adds_a_pair(&key));
            }
            // Such a key is the whole field, sent as supplied, and can hold any cookie.
            let whole = at == "header" && name.eq_ignore_ascii_case("cookie");
            if whole && let Some((_, name)) = mapped.iter().find(|(at, _)| *at == "cookie") {
                return Err(format!(
                    "the security scheme {key} has its key in the whole Cookie header, which can hold the mapped cookie {name} too, so the original input is ambiguous"
                ));
            }
            if whole {
                found.whole_cookie.get_or_insert_with(|| key.clone());
            }
            let same = match at {
                "header" => takes(at, &name.to_ascii_lowercase()),
                _ => takes(at, name),
            };
            // The one value would be the whole query, so no key can stand with it (OA32-014). It
            // can stand there alone.
            let whole = mapped.iter().find(|(at, _)| *at == "querystring");
            if at == "query"
                && let Some((_, parameter)) = whole
                && unusable(name).is_none()
            {
                return Err(format!(
                    "{parameter} is mapped as the whole query, and callers can leave it out. The security scheme {key} has its key {name} in the query, and a request with only the key does not say which it is"
                ));
            }
            if same {
                return Err(format!(
                    "{name} in the {at} is mapped, and it is also where the security scheme {key} has its key. The API key can also supply the parameter (OA31-098): a caller can have sent it as its login, with no such member in the input, and the request does not say which"
                ));
            }
            if matches!(at, "query" | "cookie" | "header") {
                if at == "query"
                    && let Some(why) = unusable(name)
                {
                    notes.push(format!(
                        "no caller can use the security scheme {key} here: its key is {name} in the query, and {why}"
                    ));
                    continue;
                }
                let one = Key {
                    scheme: key.clone(),
                    name: name.to_owned(),
                };
                let keys = match at {
                    "query" => &mut found.query,
                    "cookie" => &mut found.cookies,
                    _ => &mut found.headers,
                };
                if keys.contains(&one) {
                    continue;
                }
                if at == "query" {
                    notes.push(format!(
                        "{name} in the query is the API key of the security scheme {key}. It is no part of the input, and the host checks it"
                    ));
                }
                keys.push(one);
            }
        }
    }
    found.notes = notes;
    Ok(found)
}

/// How callers read a 401 that the binding's `failure` lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Unauthorized {
    /// As a value of the operation: nobody could sign in.
    Value,
    /// As a request to sign in, or to sign in again.
    SignIn,
    /// It depends on the caller, or on a scheme that cannot be read here.
    Either,
}

/// OA31-124: a first 401 asks for credentials, and never reaches `failure`, where a usable
/// alternative needs some that the request's input and its Paths key do not supply. A login
/// from the caller's context is not supplied in this sense. So a login that the host rejected
/// is asked for again, and is no value either. The adapter holds that with its test
/// `a_first_request_401_asks_for_the_destinations_credentials_again`. An alternative without a
/// login beside it changes nothing.
///
/// `unusable` has the names in the query that no key can have here, and `supplied` those that
/// the path has already.
pub(super) fn unauthorized(
    root: &Value,
    security: &Value,
    unusable: impl Fn(&str) -> Option<String>,
    supplied: &BTreeSet<String>,
    names_are_references: bool,
) -> Unauthorized {
    let schemes = &root["components"]["securitySchemes"];
    let (mut asks, mut unclear) = (false, false);
    let all = security.as_array().into_iter().flatten();
    for required in all.filter_map(Value::as_object) {
        // A 3.1 alternative with an unknown scheme cannot be elected.
        if !names_are_references && required.keys().any(|key| schemes.get(key).is_none()) {
            continue;
        }
        let read: Result<Vec<_>, _> = required.keys().map(|key| scheme(root, key)).collect();
        let Ok(found) = read else {
            if names_are_references {
                // OA32-033: the caller chooses then, and only its choice counts.
                return Unauthorized::Either;
            }
            unclear = true;
            continue;
        };
        // What nobody can use asks nobody, and a client certificate is no answer to a 401.
        let (mut asked, mut needs) = (true, false);
        for scheme in &found {
            let text = |name: &str| scheme[name].as_str();
            match text("type") {
                Some("mutualTLS") => asked = false,
                Some("http") => {
                    let it = text("scheme").unwrap_or_default();
                    let known = ["basic", "bearer"];
                    asked &= known.iter().any(|name| it.eq_ignore_ascii_case(name));
                    needs = true;
                }
                Some("apiKey") => match (text("in"), text("name")) {
                    (Some("query"), Some(name)) => {
                        asked &= unusable(name).is_none();
                        needs |= !supplied.contains(name);
                    }
                    (Some(_), Some(_)) => needs = true,
                    _ => asked = false,
                },
                Some("oauth2" | "openIdConnect") => needs = true,
                _ => asked = false,
            }
        }
        // OA32-023: a deprecated scheme counts only for the caller that chose it.
        let deprecated = |scheme: &&Value| scheme["deprecated"] == true;
        if asked && needs {
            match names_are_references && found.iter().any(deprecated) {
                true => unclear = true,
                false => asks = true,
            }
        }
    }
    match (asks, unclear) {
        (true, _) => Unauthorized::SignIn,
        (false, true) => Unauthorized::Either,
        (false, false) => Unauthorized::Value,
    }
}
