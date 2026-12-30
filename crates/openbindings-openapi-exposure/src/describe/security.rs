//! The logins, as an OpenAPI document holds them.
use super::Writer;
use crate::Exposed;
use http::StatusCode;
use serde_json::Value;

impl Writer<'_> {
    /// Names an address whose callers are not told of the answer to a missing sign-in, or
    /// that none is needed.
    pub(super) fn unauthorized(&mut self, one: &Exposed) {
        let all = self.logins.requirements(one);
        let (key, method, path) = (&one.key, &one.method, one.path());
        let needs = |it: &Value| it.as_object().is_some_and(|it| !it.is_empty());
        // The status that tells a caller that its sign-in is missing or wrong (RFC 9110).
        if all.iter().any(needs) && !one.declares(StatusCode::UNAUTHORIZED) {
            self.notes.push(format!(
                "{key}: a sign-in is described, and no failure with status 401 at {method} {path}. `failure` refuses that status until `Place::fails` states it",
            ));
        }
        if all.is_empty() && one.place.security.is_none() && !self.logins.schemes.is_empty() {
            self.notes.push(format!(
                "{key}: callers are told that {method} {path} needs no sign-in. State Place::security, or Place::public if that is right",
            ));
        }
        let named = all.iter().filter_map(Value::as_object);
        for name in named.flat_map(|it| it.keys()) {
            if self.logins.far(name) && !self.at.own_reading {
                self.notes.push(format!(
                    "{key}: the security scheme {name} stands outside the description, so this package's reader does not know it. If it is an API key in the query, calls with it are refused. An API key in a header or a cookie is not looked at",
                ));
            }
        }
    }
    pub(super) fn security(&self, openapi: &mut Value) {
        for (name, scheme) in &self.logins.schemes {
            openapi["components"]["securitySchemes"][name] = scheme.clone();
        }
        if !self.logins.security.is_empty() {
            openapi["security"] = self.logins.security.clone().into();
        }
    }
}
