//! What is fixed for each reason a source, a target or a call is refused.
use crate::RefusalClass;

/// One reason: its code, and what holds in every case that gives it.
pub(crate) struct Reason {
    code: &'static str,
    /// The OA31-135 class, unless the causes of one code have several.
    pub class: Option<RefusalClass>,
    /// The rule of the kinds that leaves a target out, the first when several decide it.
    /// A reason without one is this implementation's, or names its rule where it arises.
    pub rule: Option<&'static str>,
    /// The setting whose bound is the reason.
    pub limit: Option<&'static str>,
    /// What to act on, where the cause names nothing closer.
    pub at: Option<Place>,
    /// What is said of it, where the declarations show nothing more exact.
    pub said: Option<&'static str>,
}

pub(crate) enum Place {
    /// A declaration beside the target's own, or `..` for the Path Item that holds it.
    Description(&'static str),
    /// What another implementation would have to support.
    Implementation(&'static str),
}

impl Reason {
    pub fn said(&self) -> &'static str {
        self.said.unwrap_or(
            "This implementation cannot faithfully represent the declared operation profile.",
        )
    }
}

/// What is fixed for `code`.
pub(crate) fn of(code: &str) -> &'static Reason {
    const UNLISTED: &Reason = &NOTHING;
    REASONS
        .iter()
        .find(|reason| reason.code == code)
        .unwrap_or(UNLISTED)
}

const NOTHING: Reason = Reason {
    code: "",
    class: None,
    rule: None,
    limit: None,
    at: None,
    said: None,
};

/// A row: `code class "rule" <= "setting" @ place: "sentence";`, each part but the code
/// left out when the reason has none.
macro_rules! reasons {
    ($($code:literal $($class:ident)? $($rule:literal)? $(<= $limit:literal)?
        $(@ $place:ident $at:literal)? $(: $said:literal)?;)*) => {
        const REASONS: &[Reason] = &[$(Reason {
            code: $code,
            $(class: Some(RefusalClass::$class),)?
            $(rule: Some($rule),)?
            $(limit: Some($limit),)?
            $(at: Some(Place::$place($at)),)?
            $(said: Some($said),)?
            ..NOTHING
        }),*];
    };
}

reasons! {
    // Source data and the pull request.
    "missing-source":
        "The pull request names a source absent from the interface.";
    "missing-source-data" NotValid:
        "The source has no data; the kind requires an object holding document (OA31-010).";
    "expected-object" NotValid:
        "The source data is not an object holding document, location or both (OA31-010).";
    "invalid-member-name" NotValid;
    "duplicate-member" NotValid;
    "undefined-member" NotValid;
    "source-data-invalid" NotValid;
    "document-required" NotValid:
        "The source data holds neither document nor location, so it is not valid under the kind (OA31-010); embed the entry document as document.";
    "document-invalid" NotValid:
        "The source data's document is neither an object nor a string of the entry document's text, so it is not valid under the kind (OA31-010).";
    "location-invalid" NotValid:
        "The source data's location is not an absolute URI with no fragment and no userinfo, so it is not valid under the kind (OA31-010).";
    "location-unsupported" NotSupported:
        "The source data's location is an absolute URI the client cannot use as the entry document's identity, which the kind admits and this implementation does not support; give an http or https location, or none.";
    "document-retrieval-unimplemented" NotSupported;
    // The description.
    "yaml-merge-key" NotValid;
    "document-admission" NotValid;
    "location-document-unusable" Unusable;
    "unqualified-description" Excluded;
    "unsupported-kind" NotSupported:
        "This provider does not read sources of this kind; it reads local.openapi-3.0.r3, local.openapi-3.1.r3 and local.openapi-3.2.r3.";
    "poisoned-cache" NotSupported:
        "Source preparation stopped while accessing the saved analysis. Create a new provider and retry.";
    "operation-description-unavailable":
        "This implementation could not read a declaration the operation depends on.";
    // The target.
    "target-absent" Unusable;
    "path-key-unusable" Unusable "OA31-091" @ Description "..":
        "The Paths key has unmatched or nested braces. Correct its template expressions in the description (OA31-031, OA31-091).";
    "path-dot-segment-unusable" Unusable "OA31-027" @ Description "..":
        "The Paths key holds a dot segment or a backslash, which the URL parser would change, so its targets are unusable (OA31-027).";
    "path-item-resource-missing" Unusable;
    "ambiguous-path-item-merge" Unusable "OA31-028" @ Description "..":
        "A field that changes a request is present in two Path Items of its reference chain, so the Path Item is unusable (OA31-028).";
    "unqualified-method" NotSupported;
    "additional-method-excluded" Excluded "OA32-013":
        "CONNECT establishes a tunnel and is excluded by OA32-013.";
    "additional-method-reserved" Unusable;
    "additional-operation-unusable" Unusable;
    "trace-unsendable" CannotBeSent "OA31-109":
        "The TRACE request requires content, a credential, a cookie or a header parameter, so it cannot be sent (OA31-109).";
    "operation-responses-absent" Unusable "OA30-009" @ Description "/responses":
        "The operation lacks its required responses field, so its target is unusable (OA30-009).";
    "response-declaration-unusable" Unusable "OA31-023" @ Description "/responses":
        "A response media declaration is malformed, so the target is unusable (OA31-023).";
    "response-media-key-unusable" Unusable "OA31-105":
        "A response media key is not a media range, or carries q, so the target is unusable (OA31-105).";
    // Its parameters.
    "parameter-list-unusable" Unusable "OA31-029" @ Description "/parameters":
        "A parameters list holds one parameter twice, by name and in, which makes the list unusable and the target with it (OA31-029).";
    "parameter-declaration-unusable" Unusable "OA31-023":
        "An effective parameter's declaration is malformed, lacks a field, or holds a reference that does not resolve, which makes the target unusable (OA31-023).";
    "path-template-unmatched" Unusable "OA31-031":
        "A template expression of the path corresponds to no path parameter, or a path parameter to no template expression, which makes the target unusable (OA31-031).";
    "parameter-name-unusable" CannotBeSent "OA31-067":
        "A required deepObject parameter's name holds a bracket, its delimiter's written form, so it cannot be sent (OA31-067).";
    "header-parameter-unusable" "OA31-104":
        "A required header parameter names a field the kind owns or a field a header parameter cannot use, or its name is not a token. The target is unusable (OA31-071, OA31-104, OA31-108).";
    "cookie-parameter-unusable" CannotBeSent "OA31-072":
        "A required cookie parameter's name is not a token, so it cannot be sent (OA31-072).";
    "content-parameter-unusable" "OA31-063":
        "A required content parameter's media type is a form, or text in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-063, OA31-074).";
    "querystring-media-excluded" Excluded "OA32-014":
        "A whole query takes an application/x-www-form-urlencoded form (OA32-014).";
    "deep-object-shape-unusable" "OA31-059":
        "A required deepObject parameter admits no object. Only an object can be sent under this style (OA31-059).";
    "required-style-value-unsendable" "OA31-059":
        "A required value cannot be sent under its declared style (OA31-059).";
    "parameter-representation-unimplemented" NotSupported;
    // Its request body.
    "query-request-body-excluded" Excluded "OA32-012":
        "QUERY requires content and its media type (OA32-012). Declare a request body with a media type this kind can send.";
    "request-media-empty" Unusable @ Description "/requestBody/content":
        "The required request body declares no content key. Add a media type to its content map (OA31-033).";
    "request-media-unusable" "OA31-035":
        "A key of the required request body is not a media type, carries boundary, holds CR or LF, or equals another, which makes the body unusable (OA31-035).";
    "request-media-excluded" Excluded "OA31-073":
        "The request body is required and declares only multipart media other than multipart/form-data, which the kind excludes.";
    "request-media-unimplemented" NotSupported @ Implementation "the declared request media";
    "request-media-unchosen" Unusable;
    "request-charset-unsendable" "OA31-074":
        "Every key of the required request body is text in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-074).";
    "request-representation-excluded" "OA32-021":
        "The required body has no representation this kind sends.";
    "request-body-dialect-unusable" Unusable "OA31-079":
        "A member of the required request body's form has a property schema of a dialect other than OAS's own or JSON Schema 2020-12, which makes the body unusable (OA31-079).";
    "form-body-unimplemented":
        "No body is offered under the required request body's form media.";
    "form-body-non-object" "OA31-073":
        "The form body must be an object, but its declared schema admits no object (OA31-073).";
    "form-property-schema-unusable" "OA31-079":
        "A form property schema makes the required request body unusable (OA31-079).";
    "form-schema-declaration-unusable" "OA31-023":
        "A defective form schema declaration makes the required request body unusable (OA31-023).";
    "form-schema-dialect-misplaced" "OA31-019":
        "A misplaced $schema declaration makes the required form body unusable (OA31-019).";
    "form-encoding-declaration-unusable" "OA31-023":
        "A defective form encoding makes the required request body unusable (OA31-023).";
    "form-content-type-unusable" "OA31-078":
        "The required form body has a contentType declaration that needs a correction or a multipart media choice (OA31-078).";
    "form-header-unusable" "OA31-083":
        "An Encoding Object of the required multipart body requires a part header other than Content-Type, which nothing supplies, so the body is unusable (OA31-083).";
    "form-part-unsendable" "OA31-084":
        "A required multipart member declares a contentEncoding other than 7bit, 8bit or binary, so its part cannot be sent (OA31-084).";
    // Its servers and security.
    "server-url-unusable" Unusable "OA31-091" @ Description "/servers":
        "The effective server URL cannot be used. Correct the server URL in the description.";
    "server-scheme-excluded" Excluded "OA31-093":
        "Every effective server's scheme is neither http nor https, which the kind excludes, and this host accepts no base URL of the caller's own in their place.";
    "server-profile-unimplemented" @ Implementation "the declared server profile":
        "No effective server can be used: each is one this implementation cannot send to, or one a kind rule makes unusable.";
    "security-declaration-unusable" Unusable "OA31-023":
        "The effective security declaration must be an array of Security Requirement Objects (OA31-096, OA31-023).";
    "security-scheme-excluded" Unusable "OA31-098":
        "Every security alternative names an http scheme other than basic or bearer, which the kind excludes.";
    "security-alternative-unusable" Unusable "OA31-098":
        "Every security alternative is unusable under OA31-098, so no call can elect one.";
    "security-unimplemented" NotSupported @ Implementation "the declared security alternative":
        "No security alternative is one this implementation can use: each needs a client certificate it does not hold, or a scheme it does not implement.";
    // The binding's data.
    "binding-data-invalid" NotValid;
    "adaptation-unimplemented" NotSupported;
    "member-map-unusable" Unusable;
    "media-unmatched" Unusable;
    "part-media-unmatched" Unusable;
    "response-media-unmatched" Unusable;
    "array-format-unusable" Unusable;
    "array-format-required" CannotBeSent;
    // The invocation input.
    "second-input" CannotBeSent;
    "input-not-native" CannotBeSent;
    "input-duplicate-name" CannotBeSent;
    "input-member-unplaced" CannotBeSent;
    "parameter-undeclared" CannotBeSent;
    "parameter-required-absent" CannotBeSent;
    "parameter-unsendable" CannotBeSent;
    "header-parameter-repeated" CannotBeSent;
    "path-segment-empty" CannotBeSent;
    "path-dot-segment" CannotBeSent;
    "path-concrete-collision" CannotBeSent;
    "target-unserialized" CannotBeSent;
    "body-undeclared" CannotBeSent;
    "body-required-absent" CannotBeSent;
    // The context.
    "context-server-invalid" CannotBeSent;
    "context-security-invalid" CannotBeSent;
    "context-credentials-invalid" CannotBeSent;
    "caller-base-url-refused" NotSupported;
    "base-url-invalid" CannotBeSent;
    "server-needs-base-url" NotSupported;
    "server-variables-unadmitted" CannotBeSent;
    "server-url-unsendable" CannotBeSent;
    "security-unusable" Unusable;
    "credentials-origin-invalid" CannotBeSent;
    "credential-absent" CannotBeSent;
    "credential-form-invalid" CannotBeSent;
    "credential-unsendable" CannotBeSent;
    "credential-collision" CannotBeSent;
    // Budgets and the transport.
    "source-limit" NotSupported <= "source_bytes";
    "document-limit" NotSupported;
    "description-limit" NotSupported;
    "input-limit" NotSupported;
    "parameter-limit" NotSupported <= "limits.reference_steps";
    "context-limit" NotSupported <= "context_bytes";
    "target-limit" NotSupported <= "limits.target_bytes":
        "The request target exceeds limits.target_bytes.";
    "challenge-limit" NotSupported <= "result_bytes";
    "result-limit" NotSupported <= "result_bytes":
        "The result exceeds result_bytes.";
    "pull-result-limit":
        "The proposed pull additions and changes exceed result_bytes.";
    "pull-report-limit":
        "The pull report exceeds result_bytes.";
    "transport-refused" NotSupported;
}
