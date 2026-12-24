//! What is fixed for each reason a source, a target or a call is refused.
use crate::RefusalClass;

/// One reason: its code, and what holds in every case that gives it.
pub(crate) struct Reason {
    pub code: &'static str,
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
    let row = REASONS.iter().find(|reason| reason.code == code);
    debug_assert!(row.is_some(), "{code} has no row");
    row.unwrap_or(&NOTHING)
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
    "native-reference-pull":
        "Pull cannot assign changes to referenced entries.";
    "key-prefix-invalid";
    "operation-key-unresolved";
    "binding-key-occupied";
    "comparison-unavailable";
    "missing-source-data" NotValid:
        "The source has no data (OA31-010).";
    "expected-object" NotValid:
        "The source data is not an object (OA31-010).";
    "invalid-member-name" NotValid;
    "duplicate-member" NotValid;
    "undefined-member" NotValid;
    "source-data-invalid" NotValid;
    "document-required" NotValid:
        "The source data holds neither document nor location (OA31-010).";
    "document-invalid" NotValid:
        "The source data's document is neither an object nor a string (OA31-010).";
    "location-invalid" NotValid:
        "The source data's location is not an absolute URI without fragment or userinfo (OA31-010).";
    "location-unsupported" NotSupported:
        "This implementation cannot use the source data's location as the document's identity.";
    "document-retrieval-unimplemented" NotSupported;
    // The description.
    "yaml-merge-key" NotValid;
    "document-admission" NotValid;
    "resource-admission";
    "graph-admission";
    "location-document-unusable" Unusable;
    "unqualified-description" Excluded;
    "unsupported-kind" NotSupported:
        "This implementation does not read sources of this kind.";
    "poisoned-cache" NotSupported:
        "Source preparation stopped while accessing the saved analysis. Create a new provider and retry.";
    "operation-description-unavailable":
        "This implementation could not read a declaration the operation depends on.";
    // The target.
    "target-absent" Unusable;
    "path-key-unusable" Unusable "OA31-091" @ Description "..":
        "The Paths key has unmatched or nested braces (OA31-031, OA31-091).";
    "path-dot-segment-unusable" Unusable "OA31-027" @ Description "..":
        "The Paths key holds a dot segment or a backslash, which the URL parser changes (OA31-027).";
    "path-item-resource-missing" Unusable;
    "ambiguous-path-item-merge" Unusable "OA31-028" @ Description "..":
        "Two Path Items of the path's reference chain declare the same field (OA31-028).";
    "unqualified-method" NotSupported;
    "additional-method-excluded" Excluded "OA32-013":
        "CONNECT establishes a tunnel, which the kind excludes (OA32-013).";
    "additional-method-reserved" Unusable;
    "additional-method-malformed" Unusable;
    "additional-operation-unusable" Unusable;
    "trace-unsendable" CannotBeSent "OA31-109":
        "A TRACE request cannot carry the content, credential, cookie or header the operation requires (OA31-109).";
    "operation-responses-absent" Unusable "OA30-009" @ Description "/responses":
        "The operation lacks its required responses field (OA30-009).";
    "response-declaration-unusable" Unusable "OA31-023" @ Description "/responses":
        "A response media declaration is malformed (OA31-023).";
    "response-media-key-unusable" Unusable "OA31-105":
        "A response media key is not a media range, or carries q (OA31-105).";
    // Its parameters.
    "parameter-list-unusable" Unusable "OA31-029" @ Description "/parameters":
        "A parameters list declares one parameter twice (OA31-029).";
    "parameter-declaration-unusable" Unusable "OA31-023":
        "A parameter's declaration is malformed, incomplete or unresolved (OA31-023).";
    "path-template-unmatched" Unusable "OA31-031":
        "The path's template expressions do not match its path parameters (OA31-031).";
    "parameter-name-unusable" CannotBeSent "OA31-067":
        "A required deepObject parameter's name holds a bracket (OA31-067).";
    "header-parameter-unusable" "OA31-108":
        "A required header parameter's name cannot be sent as a header (OA31-071, OA31-108).";
    "cookie-parameter-unusable" CannotBeSent "OA31-072":
        "A required cookie parameter cannot be sent (OA31-072).";
    "content-parameter-unusable" "OA31-063":
        "A required content parameter's media type cannot be sent (OA31-063, OA31-074).";
    "querystring-media-excluded" Excluded "OA32-014":
        "A whole query takes JSON or an application/x-www-form-urlencoded form (OA32-014).";
    "querystring-media-unimplemented" NotSupported @ Implementation "the declared whole-query media":
        "This implementation sends JSON or an application/x-www-form-urlencoded form as a whole query (OA32-014).";
    "deep-object-shape-unusable" "OA31-059":
        "A required deepObject parameter admits no object (OA31-059).";
    "required-style-value-unsendable" "OA31-059":
        "A required value cannot be sent under its declared style (OA31-059).";
    "parameter-representation-unimplemented" NotSupported;
    // Its request body.
    "query-request-body-excluded" Excluded "OA32-012":
        "QUERY needs a request body in a media type the kind can send (OA32-012).";
    "request-media-empty" Unusable @ Description "/requestBody/content":
        "The required request body declares no media type (OA31-033).";
    "request-media-unusable" "OA31-035":
        "A content key of the required request body is unusable (OA31-035).";
    "request-media-excluded" Excluded "OA31-073":
        "The required request body declares only multipart media other than multipart/form-data (OA31-073).";
    "request-media-unimplemented" NotSupported @ Implementation "the declared request media";
    "request-media-unchosen" Unusable;
    "request-charset-unsendable" "OA31-074":
        "The required request body declares only text in a charset that cannot be sent (OA31-074).";
    "request-representation-excluded" "OA32-021":
        "The required body has no representation this kind sends.";
    "request-body-dialect-unsupported" NotSupported:
        "This implementation cannot inspect the effective form schema dialect.";
    "request-body-dialect-unusable" Unusable "OA31-079":
        "A form schema has a misplaced dialect declaration (OA31-079).";
    "form-body-unimplemented":
        "This implementation cannot send the required form body.";
    "form-body-non-object" "OA31-073":
        "The form body's schema admits no object (OA31-073).";
    "form-property-schema-unusable" "OA31-079":
        "A form property's schema is unusable (OA31-079).";
    "form-schema-declaration-unusable" "OA31-023":
        "A schema of the required form body is malformed (OA31-023).";
    "form-encoding-declaration-unusable" "OA31-023":
        "The encoding of the required form body is malformed (OA31-023).";
    "form-content-type-unusable" "OA31-078":
        "A contentType of the required form body is unusable (OA31-078).";
    "form-header-unusable" "OA31-083":
        "The required multipart body needs a part header that nothing supplies (OA31-083).";
    "form-part-unsendable" "OA31-084":
        "A required multipart member declares a contentEncoding other than 7bit, 8bit or binary (OA31-084).";
    // Its servers and security.
    "server-url-unusable" Unusable "OA31-091" @ Description "/servers":
        "The effective server URL cannot be used.";
    "server-scheme-excluded" Excluded "OA31-093":
        "No effective server is http or https (OA31-093).";
    "base-path-unusable" Unusable:
        "The description's basePath cannot be used.";
    "swagger-profile-unimplemented" NotSupported @ Implementation "the declared Swagger 2.0 feature":
        "The current experimental profile cannot realize this Swagger 2.0 operation.";
    "server-profile-unimplemented" @ Implementation "the declared server profile":
        "No effective server can be used.";
    "security-declaration-unusable" Unusable "OA31-023":
        "The effective security declaration must be an array of Security Requirement Objects (OA31-096, OA31-023).";
    "security-scheme-excluded" Unusable "OA31-098":
        "Every security alternative names an http scheme other than basic or bearer.";
    "security-alternative-unusable" Unusable "OA31-098":
        "No security alternative can be used (OA31-098).";
    "security-unimplemented" NotSupported @ Implementation "the declared security alternative":
        "This implementation supports none of the security alternatives.";
    // The binding's data.
    "binding-data-invalid" NotValid;
    "expression-failed" CannotBeSent;
    "expression-limit" NotSupported;
    "expression-declined" NotSupported;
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
    "input-not-object" CannotBeSent;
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
    "body-unsendable";
    "file-name-unsendable" CannotBeSent;
    "parameter-value-unsendable";
    "request-unbuildable";
    // The context.
    "context-server-invalid" CannotBeSent;
    "context-security-invalid" CannotBeSent;
    "context-credentials-invalid" CannotBeSent;
    "caller-base-url-refused" NotSupported;
    "base-url-invalid" CannotBeSent;
    "server-needs-base-url" NotSupported;
    "server-variables-unadmitted" CannotBeSent;
    "server-unusable";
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
