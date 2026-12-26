//! What a pull reports of a target a kind rule makes unusable, of what it leaves out of a
//! target it offers, and of keys it does not take from the description: each names the rule,
//! the declaration and what was lost.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Refusal};
use sdk::{Call, TestCall};
use serde_json_compat::{Value, json};

const FORM: &str = "multipart/form-data";
const EMPTY: &str = r#"{"204": {"description": "empty"}}"#;

fn empty() -> Value {
    serde_json_compat::from_str(EMPTY).unwrap()
}

/// A description of `version` with these Paths entries, and these components.
fn description(version: &str, paths: Value, components: Value) -> Value {
    json!({
        "openapi": version,
        "info": {"title": "Disclosures", "version": "1"},
        "servers": [{"url": "https://disclosures.example.test"}],
        "paths": paths,
        "components": components
    })
}

/// The pull's report as JSON.
async fn report(kind: &str, document: &Value) -> Value {
    let data = sdk::source_data(document, None);
    sdk::result_json(&sdk::pulled(&OpenApi::default(), kind, &data).await)["report"].clone()
}

#[tokio::test]
async fn a_31_form_discloses_binary_spellings_by_declared_edition() {
    // OA31-078 reads format: binary only under the two earlier 3.1 editions.
    let document = description(
        "3.1.2",
        json!({
            "/upload": {"post": {
                "operationId": "upload",
                "responses": empty(),
                "requestBody": {"required": true, "content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {
                        "file": {"$ref": "#/components/schemas/File"},
                        "typed": {"type":"array","items":{"type":"string","contentMediaType":"image/png"}},
                        "raw": {"contentMediaType":"image/png"},
                        "explicit": {"type":"string","format":"binary"},
                        "styled": {"type":"string","format":"binary"}
                    }},
                    "encoding": {
                        "explicit":{"contentType":"text/plain"},
                        "styled":{"style":"form"}
                    }
                }}}
            }}
        }),
        json!({"schemas": {"File": {"type": "string", "format": "binary"}}}),
    );
    let row = added(&report(KIND_31, &document).await, "upload");
    let warning = row["lossy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["reasonCode"] == "openbindings.openapi.form-legacy-binary-format")
        .expect("a pull disclosure");
    assert_eq!(warning["details"]["name"], "file");
    assert_eq!(
        warning["message"],
        r#"The form member "file" is sent as text/plain, though its schema describes binary data (OA31-078, OA31-079)."#
    );
    let warned = |row: &Value| {
        row["lossy"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["reasonCode"] == "openbindings.openapi.form-legacy-binary-format")
            .map(|w| w["details"]["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(warned(&row), ["file", "typed"]);
    for version in ["3.1.0", "3.1.1"] {
        let mut early = document.clone();
        early["openapi"] = json!(version);
        assert_eq!(
            warned(&added(&report(KIND_31, &early).await, "upload")),
            ["typed"]
        );
    }
    let mut older = document.clone();
    older["openapi"] = json!("3.0.4");
    assert!(warned(&added(&report(KIND_30, &older).await, "upload")).is_empty());
}

/// The omitted entry for the target at `pointer`.
fn omitted(report: &Value, pointer: &str) -> Value {
    report["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["details"]["target"] == pointer && e["details"].get("name").is_none())
        .cloned()
        .unwrap_or_else(|| panic!("{pointer} is not omitted: {report}"))
}

/// The added entry for the binding `key`.
fn added(report: &Value, key: &str) -> Value {
    report["added"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == format!("{key}.{}", sdk::SOURCE))
        .cloned()
        .unwrap_or_else(|| panic!("{key} is not added: {report}"))
}

#[tokio::test]
async fn a_path_template_and_its_parameters_must_correspond() {
    // OA31-031: a template expression with no path parameter, and a path parameter in no
    // template expression, each make the target unusable; the report names which.
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let document = description(
            version,
            json!({
                "/users/{userId}/repos": {"get": {
                    "parameters": [{"name": "per_page", "in": "query", "schema": {"type": "integer"}}],
                    "responses": empty()
                }},
                "/files": {"get": {
                    "parameters": [{"name": "other", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "responses": empty()
                }}
            }),
            json!({}),
        );
        let report = report(kind, &document).await;
        let unnamed = omitted(&report, "/paths/~1users~1{userId}~1repos/get");
        assert_eq!(unnamed["status"], "excluded", "{version}");
        assert_eq!(unnamed["rule"], "OA31-031");
        assert_eq!(
            unnamed["reasonCode"],
            "openbindings.openapi.path-template-unmatched"
        );
        assert!(
            unnamed["message"]
                .as_str()
                .unwrap()
                .contains(r#"The template expression "{userId}" of the path "/users/{userId}/repos" corresponds to no declared path parameter"#),
            "{unnamed}"
        );
        let stray = omitted(&report, "/paths/~1files/get");
        assert_eq!(stray["status"], "excluded", "{version}");
        assert_eq!(stray["rule"], "OA31-031");
        assert!(
            stray["message"]
                .as_str()
                .unwrap()
                .contains(r#"The path parameter "other" at "/paths/~1files/get/parameters/0" appears in no template expression"#),
            "{stray}"
        );
        // A call of either refuses before any request, saying the same.
        let data = sdk::source_data(&document, None);
        let request = sdk::request(
            kind,
            &data,
            &json!({"path": "/users/{userId}/repos", "method": "get"}),
            None,
        );
        match OpenApi::default().call_result(&request, None).await {
            Ok(Call::Refused(refusal)) => {
                assert_eq!(refusal.code(), "path-template-unmatched");
                assert!(refusal.message().unwrap().contains("OA31-031"));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_path_parameter_reports_its_string_required_value() {
    let document = description(
        "3.1.2",
        json!({"/items/{id}":{"get":{"parameters":[{"in":"path","name":"id","required":"yes","schema":{}}],"responses":empty()}}}),
        json!({}),
    );
    let rows = report(KIND_31, &document).await;
    let row = omitted(&rows, "/paths/~1items~1{id}/get");
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains(r#"declares required as the string "yes", not true"#),
        "{row}"
    );
}

#[tokio::test]
async fn a_malformed_parameter_declaration_is_excluded_naming_it() {
    // OA31-023: a path parameter without required true, and a reference to a missing
    // component, make the declaration unusable and the target with it.
    let document = description(
        "3.1.2",
        json!({
            "/a/{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "schema": {"type": "string"}}],
                "responses": empty()
            }},
            "/b": {"get": {
                "parameters": [{"$ref": "#/components/parameters/Missing"}],
                "responses": empty()
            }}
        }),
        json!({"parameters": {}}),
    );
    let report = report(KIND_31, &document).await;
    let optional = omitted(&report, "/paths/~1a~1{id}/get");
    assert_eq!(optional["status"], "excluded");
    assert_eq!(optional["rule"], "OA31-023");
    assert!(
        optional["message"]
            .as_str()
            .unwrap()
            .contains(r#"The path parameter "id" at "/paths/~1a~1{id}/get/parameters/0" does not declare required: true"#),
        "{optional}"
    );
    let missing = omitted(&report, "/paths/~1b/get");
    assert_eq!(missing["status"], "excluded");
    assert_eq!(missing["rule"], "OA31-023");
    assert!(
        missing["message"].as_str().unwrap().contains(
            r##"holds a reference "#/components/parameters/Missing" that does not resolve"##
        ),
        "{missing}"
    );
    // Exclusions leave a pull complete, so they never stand in the way of pruning.
    let data = sdk::source_data(&document, None);
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_31, &data)
        .await
        .ok()
        .unwrap();
    assert!(pulled.complete());
}

#[tokio::test]
async fn undefined_response_keys_are_notes_on_added_and_current_bindings() {
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_31, "3.1.2")] {
        let yaml = format!(
            r#"openapi: {version}
info: {{title: Responses, version: '1'}}
servers: [{{url: 'https://api.example.test'}}]
paths:
  /a:
    post:
      operationId: createA
      responses:
        200: {{description: ok}}
        404.0: {{description: missing}}
        4xx: {{$ref: 'ignored.yaml'}}
        x-example: {{description: extension}}
  /b:
    get:
      operationId: getB
      responses:
        '200': {{description: ok}}
"#
        );
        let provider = OpenApi::default();
        let first = sdk::pull_new(&provider, kind, &sdk::source_data(&json!(yaml), None))
            .await
            .ok()
            .unwrap();
        assert!(first.exhaustive() && first.complete());
        assert_eq!(first.targets(), 2);
        let report = &sdk::result_json(&first.result)["report"];
        assert!(added(report, "getB").get("lossy").is_none());
        let added = added(report, "createA");

        let second = sdk::pull_document(&provider, first.document, sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        assert!(second.exhaustive() && second.complete());
        let report = sdk::result_json(&second.result);
        let current = report["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["binding"] == "createA.api")
            .unwrap();
        assert_eq!(current["status"], "current");
        for (notes, code) in [
            (&added["lossy"], "reasonCode"),
            (&current["notices"], "code"),
        ] {
            let notes = notes.as_array().unwrap();
            assert_eq!(notes.len(), 2);
            for key in ["404.0", "4xx"] {
                let message = format!(
                    r#"Pull ignores the undefined Responses Object key "{key}" (OA31-023)."#
                );
                assert!(
                    notes.iter().any(|note| note[code]
                        == "openbindings.openapi.response-key-ignored"
                        && note["message"].as_str().unwrap().starts_with(&message)),
                    "{notes:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn malformed_response_media_dependencies_are_excluded_at_their_declarations() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let document = description(
            version,
            json!({
                "/undefined":{"get":{"responses":{"404.0":{"description":"missing"}}}},
                "/scalar":{"get":{"responses":{"200":7}}},
                "/content":{"get":{"responses":{"200":{"description":"ok","content":"oops"}}}},
                "/media":{"get":{"responses":{"200":{"description":"ok","content":{"application/json":"oops"}}}}},
                "/ref":{"get":{"responses":{"200":{"$ref":"#/components/responses/Bad"}}}}
            }),
            json!({"responses":{"Bad":{"description":"bad","content":"oops"}}}),
        );
        let pulled = sdk::pull_new(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&document, None),
        )
        .await
        .ok()
        .unwrap();
        assert!(pulled.complete());
        let report = &sdk::result_json(&pulled.result)["report"];
        for (target, pointer, phrase) in [
            (
                "undefined",
                "/paths/~1undefined/get/responses",
                "no defined response key",
            ),
            (
                "scalar",
                "/paths/~1scalar/get/responses/200",
                "Response Object",
            ),
            (
                "content",
                "/paths/~1content/get/responses/200/content",
                "content field",
            ),
            (
                "media",
                "/paths/~1media/get/responses/200/content/application~1json",
                "Media Type Object",
            ),
            ("ref", "/components/responses/Bad/content", "content field"),
        ] {
            let entry = omitted(report, &format!("/paths/~1{target}/get"));
            assert_eq!(entry["status"], "excluded", "{entry}");
            assert_eq!(entry["rule"], "OA31-023");
            assert_eq!(
                entry["reasonCode"],
                "openbindings.openapi.response-declaration-unusable"
            );
            assert_eq!(entry["details"]["declaration"], pointer);
            let message = entry["message"].as_str().unwrap();
            assert!(
                message.contains(phrase) && message.contains("OA31-023"),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn an_unrecognized_description_failure_reports_an_implementation_limit() {
    let doc = description(
        "3.1.2",
        json!({"/input":{"post":{"requestBody":"oops","responses":empty()}}}),
        json!({}),
    );
    let result = report(KIND_31, &doc).await;
    let row = omitted(&result, "/paths/~1input/post");
    assert_eq!(row["status"], "implementation-unsupported", "{row}");
    assert!(row.get("rule").is_none());
    assert_eq!(
        row["message"],
        "This implementation could not read a declaration the operation depends on. Correct the description at \"/paths/~1input/post/requestBody\"."
    );
    assert_eq!(
        row["details"]["declaration"],
        "/paths/~1input/post/requestBody"
    );
}

#[tokio::test]
async fn a_30_mutual_tls_scheme_is_malformed_and_disables_only_its_alternative() {
    // OA30-024: OAS 3.0.4 defines no mutualTLS scheme, so an alternative naming one is
    // unusable; alone it leaves the target excluded, beside an anonymous one it does not.
    let components = json!({"securitySchemes": {"cert": {"type": "mutualTLS"}}});
    let document = description(
        "3.0.4",
        json!({
            "/only": {"get": {"security": [{"cert": []}], "responses": empty()}},
            "/mixed": {"get": {"security": [{"cert": []}, {}], "responses": empty()}}
        }),
        components,
    );
    let report = report(KIND_30, &document).await;
    let only = omitted(&report, "/paths/~1only/get");
    assert_eq!(only["status"], "excluded");
    assert_eq!(only["rule"], "OA31-098");
    let message = only["message"].as_str().unwrap();
    assert!(
        message.contains(r#""cert" is a mutualTLS scheme, which OpenAPI 3.0 does not define (OA30-024, OA31-023)"#),
        "{message}"
    );
    assert!(!message.contains("not declared invalid"), "{message}");
    let mixed = added(&report, "get_mixed");
    assert!(
        mixed["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |n| n["reasonCode"] == "openbindings.openapi.security-alternative-unavailable"
                    && n["message"].as_str().unwrap().contains("OA30-024")
            )
    );
}

#[tokio::test]
async fn a_form_a_kind_rule_makes_unusable_names_the_rule_and_the_member() {
    let form = |version: &str, schema: Value, encoding: Value| {
        description(
            version,
            json!({"/upload": {"post": {
                "requestBody": {"required": true, "content": {"multipart/form-data": {
                    "schema": schema, "encoding": encoding
                }}},
                "responses": empty()
            }}}),
            json!({}),
        )
    };
    let string = json!({"type": "string"});
    // A part goes without another header its Encoding Object requires (OA31-083), and pull says so.
    let header = form(
        "3.1.2",
        json!({"type": "object", "properties": {"f": string}}),
        json!({"f": {"headers": {
            "X-Rate": {"required": true, "schema": string},
            "X-Note": {"schema": string}
        }}}),
    );
    let rows = report(KIND_31, &header).await;
    let row = added(&rows, "post_upload");
    let notes = row["lossy"].as_array().unwrap();
    let left: Vec<_> = notes
        .iter()
        .filter(|n| n["reasonCode"] == "openbindings.openapi.part-header-left-out")
        .collect();
    assert_eq!(left.len(), 1, "{rows}");
    assert_eq!(
        left[0]["message"],
        r#"The part of the multipart member "f" is sent without the header "X-Rate", which its Encoding Object requires. RFC 7578 allows a form part no such header (OA31-083)."#
    );
    // A member that cannot be sent is left out, and no note says how it goes (OA30-017).
    let listed = json!({"type": ["string", "null"], "format": "byte"});
    let api = form(
        "3.0.4",
        json!({"type": "object", "properties": {"f": listed, "g": string}}),
        json!({}),
    );
    let rows = report(KIND_30, &api).await;
    let notes = added(&rows, "post_upload")["lossy"].to_string();
    assert!(notes.contains("OA30-017"), "{notes}");
    assert!(!notes.contains("part-transfer-encoding"), "{notes}");
    // The note is true and complete: a declared member, a header behind a reference, and a
    // transfer header that settles no coding.
    let required = |schema: Value| json!({"required": true, "schema": schema});
    let transfer = "Content-Transfer-Encoding";
    let sent_without = |header: &str, why: &str| {
        Some(format!(
            r#"The part of the multipart member "f" is sent without the header "{header}", which its Encoding Object requires{why} (OA31-083)."#
        ))
    };
    for (member, name, header, said) in [
        ("ghost", "X-A", required(string.clone()), None),
        // What is not sent is not read, so a wrong declaration of it changes nothing (OA31-023).
        ("f", "X-A", json!(5), None),
        ("f", "X-A", json!({"$ref": 3}), None),
        (
            "f",
            "X-A",
            json!({"$ref": "#/components/headers/Need"}),
            sent_without("X-A", ". RFC 7578 allows a form part no such header"),
        ),
        (
            "f",
            "X-A",
            json!({"$ref": "#/components/headers/None"}),
            None,
        ),
        (
            "f",
            transfer,
            required(string.clone()),
            sent_without(transfer, " without saying which coding"),
        ),
        (
            "f",
            transfer,
            required(json!({"type": "string", "enum": ["base64"]})),
            None,
        ),
    ] {
        let mut api = form(
            "3.1.2",
            json!({"type": "object", "properties": {"f": string}}),
            json!({member: {"headers": {name: header}}}),
        );
        api["components"]["headers"] = json!({"Need": required(string.clone())});
        let rows = report(KIND_31, &api).await;
        let notes = added(&rows, "post_upload")["lossy"].as_array().cloned();
        let left = (notes.into_iter().flatten())
            .find(|n| n["reasonCode"] == "openbindings.openapi.part-header-left-out")
            .map(|n| n["message"].as_str().unwrap().to_owned());
        assert_eq!(left, said, "{member} {name}: {rows}");
    }
    // Required and optional byte members both offer the encoded text and disclose the header.
    for required in [json!(["f"]), json!([])] {
        let mut schema =
            json!({"type":"object","properties":{"f":{"type":"string","format":"byte"}}});
        if required != json!([]) {
            schema["required"] = required;
        }
        let doc = form("3.0.4", schema, json!({}));
        let rows = report(KIND_30, &doc).await;
        assert_eq!(rows["omitted"], json!([]));
        let note = &added(&rows, "post_upload")["lossy"][0];
        assert_eq!(
            note["reasonCode"],
            "openbindings.openapi.part-transfer-encoding"
        );
        assert_eq!(
            note["message"],
            r#"The multipart member "f" is sent as encoded text with Content-Transfer-Encoding: base64 (OA31-084, OA30-019)."#
        );
    }
}

/// The note on encoded text says what a call sends. In 3.2 an `anyOf` with an entry that states no
/// type gives no coding (OA32-020), and `items` beside `prefixItems` describe only what follows.
#[tokio::test]
async fn a_pull_notes_encoded_text_only_where_a_call_sends_it() {
    let coded = json!({"type": "string", "contentEncoding": "base64"});
    let list = |items: &Value| json!({"type": "array", "items": items});
    let ambiguous = json!({"anyOf": [coded, {"maxLength": 9}]});
    let nullable = json!({"anyOf": [coded, {"type": "null"}]});
    let mut first = list(&coded);
    first["prefixItems"] = json!([{"type": "string"}]);
    let mut one = json!({"anyOf": [list(&coded), {"maxItems": 3}]});
    let mut cases = vec![(one.clone(), false)];
    one["type"] = json!("array");
    cases.push((one, false));
    cases.extend([
        (list(&ambiguous), false),
        (list(&nullable), true),
        (list(&coded), true),
        (first, false),
        (ambiguous, false),
        (nullable, true),
        (coded, true),
    ]);
    for (schema, encoded) in cases {
        for encoding in [json!({}), json!({"f": {"contentType": "text/plain"}})] {
            let case = format!("{schema} {encoding}");
            let schema = json!({"type": "object", "properties": {"f": schema}});
            let content = json!({(FORM): {"schema": schema, "encoding": encoding}});
            let upload = json!({"requestBody": {"content": content}, "responses": empty()});
            let api = description("3.2.0", json!({"/upload": {"post": upload}}), json!({}));
            let rows = report(KIND_32, &api).await;
            let notes = added(&rows, "post_upload")["lossy"].to_string();
            let noted = notes.contains("part-transfer-encoding");
            assert_eq!(noted, encoded, "{case}: {notes}");

            let text = json!("YWI=");
            let value = match schema["properties"]["f"].to_string().contains("array") {
                true => json!([text]),
                false => text,
            };
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let request = sdk::request(
                KIND_32,
                &sdk::source_data(&api, None),
                &json!({"path": "/upload", "method": "post"}),
                None,
            );
            let input = json!({"body": {"f": value}}).to_string();
            let (_, why) = sdk::diagnosed(&provider, request, &[&input]).await;
            assert!(why.is_none(), "{case}: {why:?}");
            let sent = seen.borrow_mut().pop().unwrap().body.unwrap();
            let field = sent.contains("Content-Transfer-Encoding: base64");
            assert_eq!(field, encoded, "{case}: {sent}");
        }
    }
}

#[tokio::test]
async fn text_in_a_charset_the_kind_cannot_send_is_never_chosen() {
    // OA31-074: beside a sendable key, an ISO-8859-1 key is passed over; alone, it leaves a
    // required body unusable.
    let body = |content: Value| {
        json!({"post": {
            "requestBody": {"required": true, "content": content},
            "responses": empty()
        }})
    };
    let document = description(
        "3.1.2",
        json!({
            "/both": body(json!({"text/plain; charset=iso-8859-1": {}, "text/csv": {}})),
            "/latin": body(json!({"text/plain; charset=iso-8859-1": {}}))
        }),
        json!({}),
    );
    let data = sdk::source_data(&document, None);
    let result = sdk::pulled(&OpenApi::default(), KIND_31, &data).await;
    let wire = sdk::result_json(&result);
    let binding = &wire["additions"]["bindings"][format!("post_both.{}", sdk::SOURCE)];
    assert_eq!(binding["data"]["media"], "text/csv", "{wire}");
    let entry = omitted(&wire["report"], "/paths/~1latin/post");
    assert_eq!(entry["status"], "excluded");
    assert_eq!(entry["rule"], "OA31-074");
    assert_eq!(
        entry["reasonCode"],
        "openbindings.openapi.request-charset-unsendable"
    );
}

#[tokio::test]
async fn a_constant_a_call_would_refuse_stays_a_member_and_is_disclosed() {
    // A required parameter admitting only null gives no value, and an empty path value
    // names another resource: neither is written as a constant a call would refuse.
    let document = description(
        "3.1.2",
        json!({
            "/params": {"get": {
                "parameters": [{"name": "mode", "in": "query", "required": true, "schema": {"const": null}}],
                "responses": empty()
            }},
            "/items/{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"const": ""}}],
                "responses": empty()
            }},
            "/search": {"get": {
                "parameters": [{"in":"query","name":"tags","required":true,"style":"spaceDelimited","schema":{"const":["a b"]}}],
                "responses":empty()
            }},
            "/search/{tags}": {"get": {
                "parameters": [
                    {"in":"path","name":"tags","required":true,"schema":{"type":"string"}},
                    {"in":"query","name":"tags","required":true,"style":"spaceDelimited","schema":{"const":["a b"]}}
                ], "responses":empty()
            }},
            "/dialect": {"get": {
                "parameters": [{"name": "colour", "in": "query", "required": true, "schema": {
                    "$schema": "https://example.test/other-dialect", "const": "blue"
                }}],
                "responses": empty()
            }}
        }),
        json!({}),
    );
    let data = sdk::source_data(&document, None);
    let result = sdk::pulled(&OpenApi::default(), KIND_31, &data).await;
    let wire = sdk::result_json(&result);
    for (key, member, location) in [
        ("get_params", "mode", "query"),
        ("get_items_id", "id", "path"),
        ("get_search_tags", "tags", "query"),
        ("get_search", "tags", "query"),
    ] {
        let binding = &wire["additions"]["bindings"][format!("{key}.{}", sdk::SOURCE)];
        let mapped = if key == "get_search_tags" {
            "query_tags"
        } else {
            member
        };
        assert_eq!(binding["data"]["input"][location][member], mapped, "{wire}");
        let entry = added(&wire["report"], key);
        let loss = entry["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["reasonCode"] == "openbindings.openapi.parameter-constant-unsendable")
            .unwrap_or_else(|| panic!("{entry}"));
        if member == "tags" {
            assert!(
                loss["message"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("the item at \"/{mapped}/0\" holds a space")),
                "{loss}"
            );
        }
        assert_eq!(loss["details"]["in"], location);
        assert_eq!(loss["details"]["name"], member);
    }
    // A schema of a dialect this implementation does not read gives no constant: the
    // caller's member stays, and the loss is disclosed.
    let binding = &wire["additions"]["bindings"][format!("get_dialect.{}", sdk::SOURCE)];
    assert_eq!(binding["data"]["input"]["query"]["colour"], "colour");
    let entry = added(&wire["report"], "get_dialect");
    assert!(
        entry["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["reasonCode"] == "openbindings.openapi.schema-not-projected"),
        "{entry}"
    );
}

#[tokio::test]
async fn schemas_and_headers_pull_does_not_carry_are_disclosed() {
    let document = description(
        "3.1.2",
        json!({
            "/note": {"put": {
                "requestBody": {"required": true, "content": {"text/plain": {"schema": {"type": "string", "maxLength": 100}}}},
                "responses": empty()
            }},
            "/plain": {"put": {
                "requestBody": {"required": true, "content": {"text/plain": {"schema": {"type": "string", "description": "free"}}}},
                "responses": empty()
            }},
            "/head": {"head": {
                "responses": {"200": {"description": "x", "headers": {"ETag": {"schema": {"type": "string"}}}}}
            }},
            "/word": {"get": {
                "responses": {"200": {"description": "x", "content": {"text/plain": {"schema": {"type": "string", "enum": ["a", "b"]}}}}}
            }}
        }),
        json!({}),
    );
    let report = report(KIND_31, &document).await;
    let losses = |key: &str| -> Vec<String> {
        added(&report, key)["lossy"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|l| l["reasonCode"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        losses("put_note"),
        ["openbindings.openapi.schema-not-projected"]
    );
    // A schema saying no more than that the text is a string loses nothing.
    assert!(losses("put_plain").is_empty());
    assert_eq!(
        losses("head_head"),
        ["openbindings.openapi.response-headers-not-projected"]
    );
    assert_eq!(
        losses("get_word"),
        ["openbindings.openapi.response-schema-not-projected"]
    );
}

#[tokio::test]
async fn a_success_cookie_has_one_disclosure_with_or_without_a_cookie_api_key() {
    let header = json!({"schema":{"type":"string"}});
    let omitted =
        "The operation's output never carries the cookie that Set-Cookie sets (OA31-123).";
    for (kind, version, schemes, context) in [
        (
            KIND_30,
            "3.0.4",
            json!({"SessionCookie":{"type":"apiKey","in":"cookie","name":"session"}}),
            "A declared cookie API key takes the cookie as context.",
        ),
        (
            KIND_31,
            "3.1.2",
            json!({"HeaderKey":{"type":"apiKey","in":"header","name":"X-Key"}}),
            "No declared cookie API key can send the cookie back.",
        ),
    ] {
        let mut document = description(
            version,
            json!({
                "/setcookie/session":{"post":{"operationId":"signIn","security":[],"responses":{
                    "200":{"description":"Signed in","headers":{"sEt-CoOkIe":header,"X-Trace":header},
                        "content":{"application/json":{"schema":{"type":"object"}}}}
                }}},
                "/failure":{"get":{"operationId":"failure","responses":{
                    "204":{"description":"Done"},"401":{"description":"Failed","headers":{"Set-Cookie":header}}
                }}}
            }),
            json!({"securitySchemes":schemes}),
        );
        let report_with_trace = report(kind, &document).await;
        assert_eq!(
            added(&report_with_trace, "signIn")["lossy"],
            json!([{
                "reasonCode":"openbindings.openapi.response-headers-not-projected",
                "message":format!("The operation's output leaves out the declared headers and the cookie that Set-Cookie sets (OA31-123). The binding's output map can add headers at /output/header. {context}"),
                "details":{"remedy":{"kind":"bindingData","target":"/output/header"}}
            }])
        );
        assert!(added(&report_with_trace, "failure").get("lossy").is_none());
        document["paths"]["/setcookie/session"]["post"]["responses"]["200"]["headers"] =
            json!({"Set-Cookie":header});
        let data = sdk::source_data(&document, None);
        let first = sdk::pull_new(&OpenApi::default(), kind, &data)
            .await
            .ok()
            .unwrap();
        let has_cookie_key = context.starts_with("A declared cookie API key");
        // The message already says where the cookie goes. Without a key, nothing is wrong.
        let expected = |field: &str, code: &str| {
            let mut notice = json!({"message":format!("{omitted} {context}")});
            notice[field] = json!(format!("openbindings.openapi.{code}"));
            if has_cookie_key {
                notice["details"] = json!({"remedy":{"kind":"context","target":"/credentials"}});
            }
            json!([notice])
        };
        let first_report = sdk::result_json(&first.result);
        assert_eq!(
            added(&first_report["report"], "signIn")["lossy"],
            expected("reasonCode", "response-headers-not-projected")
        );
        let second = sdk::pull_document(&OpenApi::default(), first.document, sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        let second_report = sdk::result_json(&second.result);
        let sign_in = second_report["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["binding"] == "signIn.api")
            .unwrap();
        assert_eq!(sign_in["status"], "current");
        assert_eq!(
            sign_in["notices"],
            expected("code", "response-cookie-not-projected")
        );
        assert!(second.complete());
    }
}

#[tokio::test]
async fn multipart_choices_are_offered_disclosed_and_preserved_on_refresh() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let photo = json!({"type":"string"});
        let upload = |types: &str| {
            json!({"post":{
                "operationId":"upload",
                "requestBody":{"required":true,"content":{"multipart/form-data":{
                    "schema":{"type":"object","properties":{"photo":photo},"required":["photo"]},
                    "encoding":{"photo":{"contentType":types}}
                }}},
                "responses":empty()
            }})
        };
        let mut api = description(
            version,
            json!({"/upload":upload("image/*, image/png, image/jpeg")}),
            json!({}),
        );
        let run = sdk::pull_new(&OpenApi::default(), kind, &sdk::source_data(&api, None))
            .await
            .ok()
            .unwrap();
        let first = sdk::result_json(&run.result);
        assert_eq!(
            first["additions"]["bindings"]["upload.api"]["data"]["partMedia"],
            json!({"photo":"image/png"})
        );
        let entry = added(&first["report"], "upload");
        assert!(entry["lossy"].as_array().unwrap().iter().any(|note| note == &json!({
            "reasonCode":"openbindings.openapi.part-media-chosen",
            "message":"Pull chose \"image/png\" for the multipart member \"photo\". The binding's partMedia can also choose from \"image/*\", \"image/jpeg\" (OA31-078)."
        })), "{entry}");

        let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
        obi["bindings"]["upload.api"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("partMedia");
        let recheck = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&obi.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&recheck.result);
        let row = &result["report"]["existing"][0];
        assert_eq!(
            row["proposal"]["data"]["partMedia"],
            json!({"photo":"image/png"})
        );
        assert_eq!(
            row["notices"][0]["code"],
            "openbindings.openapi.part-media-chosen"
        );
        obi["bindings"]["upload.api"]["data"]["partMedia"]["photo"] = json!("IMAGE/JPEG");
        let recheck = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&obi.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&recheck.result);
        assert_eq!(
            result["report"]["existing"][0]["status"], "current",
            "{result}"
        );

        // A source refresh can propose other binding changes while keeping this choice.
        api["paths"]["/upload"]["post"]["parameters"] = json!([
            {"in":"query","name":"size","schema":{"type":"integer"}}
        ]);
        obi["sources"][sdk::SOURCE]["data"]["document"] = api.clone();
        let refreshed = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&obi.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&refreshed.result);
        let row = &result["report"]["existing"][0];
        assert_eq!(row["status"], "stale", "{row}");
        assert_eq!(
            row["proposal"]["data"]["partMedia"],
            json!({"photo":"IMAGE/JPEG"})
        );

        let mut renamed = obi.clone();
        let media = &mut renamed["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/upload"]["post"]
            ["requestBody"]["content"]["multipart/form-data"];
        media["schema"]["properties"] = json!({"file":photo});
        media["schema"]["required"] = json!(["file"]);
        let encoding = media["encoding"]
            .as_object_mut()
            .unwrap()
            .remove("photo")
            .unwrap();
        media["encoding"]["file"] = encoding;
        let refreshed = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&renamed.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&refreshed.result);
        let row = &result["report"]["existing"][0];
        assert_eq!(
            row["proposal"]["data"]["partMedia"],
            json!({"file":"IMAGE/JPEG"}),
            "{row}"
        );
        assert!(row["message"].as_str().unwrap().contains("IMAGE/JPEG"));

        let mut identity = renamed.clone();
        let input = &mut identity["operations"]["upload"]["input"];
        let schema = input["properties"]
            .as_object_mut()
            .unwrap()
            .remove("payload")
            .unwrap();
        input["properties"]["body"] = schema;
        input["required"] = json!(["body"]);
        identity["bindings"]["upload.api"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("input");
        let refreshed = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&identity.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&refreshed.result);
        let proposal = &result["report"]["existing"][0]["proposal"];
        assert_eq!(
            proposal["data"]["partMedia"],
            json!({"file":"IMAGE/JPEG"}),
            "{proposal}"
        );
        assert!(proposal["data"].get("input").is_none());
        assert!(
            proposal.get("input").is_none(),
            "the native request schema is authored"
        );
        let mut range = renamed.clone();
        range["bindings"]["upload.api"]["data"]["media"] = json!("multipart/form-data");
        let content = &mut range["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/upload"]["post"]
            ["requestBody"]["content"];
        content["application/json"] =
            json!({"schema":{"type":"object","properties":{"photo":{"type":"string"}}}});
        content["multipart/form-data"]["encoding"]["file"]["contentType"] = json!("image/*");
        let refreshed = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&range.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&refreshed.result);
        let proposal = &result["report"]["existing"][0]["proposal"];
        assert_eq!(
            proposal["data"]["partMedia"],
            json!({"file":"IMAGE/JPEG"}),
            "{result}"
        );
        assert_eq!(proposal["data"]["media"], "multipart/form-data");
        assert_eq!(
            proposal["input"]["properties"]["payload"]["properties"]["file"]["contentEncoding"],
            "base64"
        );

        let media = &mut renamed["sources"][sdk::SOURCE]["data"]["document"]["paths"]["/upload"]["post"]
            ["requestBody"]["content"]["multipart/form-data"];
        media["schema"]["properties"]["second"] = photo.clone();
        media["encoding"]["second"] = media["encoding"]["file"].clone();
        let refreshed = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&renamed.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&refreshed.result);
        let row = &result["report"]["existing"][0];
        assert_eq!(
            row["proposal"]["data"]["partMedia"],
            json!({"file":"image/png","second":"image/png"}),
            "{row}"
        );
        assert!(row["message"].as_str().unwrap().contains("IMAGE/JPEG"));

        api["paths"]["/upload"] = upload("image/*, application/*+json");
        let omitted = report(kind, &api).await["omitted"][0].clone();
        assert_eq!(omitted["status"], "excluded", "{omitted}");
        assert_eq!(omitted["rule"], "OA31-078");
        assert!(omitted["details"].get("partMediaRequired").is_none());
        let range_message = "The form member \"photo\" cannot be sent: its contentType is a list or range, so the binding's partMedia must choose its type (OA31-078).";
        assert_eq!(omitted["message"], range_message);

        obi["sources"][sdk::SOURCE]["data"]["document"] = api;
        obi["bindings"]["upload.api"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("input");
        obi["operations"]["upload"]
            .as_object_mut()
            .unwrap()
            .remove("input");
        obi["operations"]["jsonUpload"] = obi["operations"]["upload"].clone();
        obi["bindings"]["jsonUpload.api"] = obi["bindings"]["upload.api"].clone();
        obi["bindings"]["jsonUpload.api"]["operation"] = json!("jsonUpload");
        obi["bindings"]["jsonUpload.api"]["data"]["partMedia"]["photo"] =
            json!("application/sample+json");
        obi["operations"]["noChoice"] = obi["operations"]["upload"].clone();
        obi["bindings"]["noChoice.api"] = obi["bindings"]["upload.api"].clone();
        obi["bindings"]["noChoice.api"]["operation"] = json!("noChoice");
        obi["bindings"]["noChoice.api"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("partMedia");
        let recheck = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&obi.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&recheck.result);
        let rows = result["report"]["existing"].as_array().unwrap();
        let no_choice = rows
            .iter()
            .find(|row| row["binding"] == "noChoice.api")
            .unwrap();
        assert_eq!(no_choice["status"], "unassessed");
        assert_eq!(no_choice["message"], range_message);
        let proposal =
            |binding: &str| &rows.iter().find(|row| row["binding"] == binding).unwrap()["proposal"];
        let json_proposal = proposal("jsonUpload.api");
        assert_eq!(
            json_proposal["data"]["partMedia"]["photo"],
            "application/sample+json"
        );
        assert!(
            json_proposal["input"]["properties"]["payload"]["properties"]["photo"]
                .get("contentEncoding")
                .is_none()
        );
        let proposal = proposal("upload.api");
        assert_eq!(
            proposal["data"]["partMedia"],
            json!({"photo":"IMAGE/JPEG"}),
            "{result}"
        );
        assert_eq!(proposal["data"]["input"]["body"], "payload");
        assert_eq!(
            proposal["input"]["properties"]["payload"]["properties"]["photo"]["contentEncoding"],
            "base64"
        );
    }
}

#[tokio::test]
async fn renamed_multipart_targets_project_authored_choices_and_explain_remaining_failures() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let operation = json!({"post":{"operationId":"upload","parameters":[{"in":"path","name":"id","required":true,"schema":{"type":"string"}}],
            "requestBody":{"required":true,"content":{"multipart/form-data":{
                "schema":{"type":"object","properties":{"photo":{"type":"string"}}},
                "encoding":{"photo":{"contentType":"image/*"}}
            }}},"responses":empty()}});
        let doc = description(version, json!({"/new/{id}":operation}), json!({}));
        for (old, slot) in [("/new/{old}", "old"), ("/old/{id}", "id")] {
            let mut obi = json!({"openbindings":"0.2.0","operations":{"upload":{}},
                "bindings":{"upload.api":{"operation":"upload","source":"api","data":{"path":old,"method":"post",
                    "partMedia":{"photo":"image/png"},"input":{"path":{slot:"id"},"body":"payload"}}}},
                "sources":{"api":{"kind":kind,"data":{"document":doc}}}});
            let refresh = |doc: Value| async move {
                let run = sdk::pull_document(
                    &OpenApi::default(),
                    sdk::conformant(&doc.to_string()),
                    sdk::SOURCE,
                )
                .await
                .ok()
                .unwrap();
                sdk::result_json(&run.result)["report"]["existing"][0].clone()
            };
            let row = refresh(obi.clone()).await;
            assert_eq!(row["status"], "stale", "{row}");
            assert_eq!(row["proposal"]["data"]["path"], "/new/{id}");
            assert_eq!(
                row["proposal"]["input"]["properties"]["payload"]["properties"]["photo"]["contentEncoding"],
                "base64"
            );
            let media = &mut obi["sources"]["api"]["data"]["document"]["paths"]["/new/{id}"]["post"]
                ["requestBody"]["content"]["multipart/form-data"];
            media["schema"]["properties"]["cover"] = json!({"type":"string"});
            media["encoding"]["cover"] = json!({"contentType":"image/*"});
            media["schema"]["required"] = json!(["cover"]);
            let row = refresh(obi.clone()).await;
            assert_eq!(row["status"], "unassessed", "{row}");
            assert_eq!(
                row["message"],
                "The form member \"cover\" cannot be sent: its contentType is a list or range, so the binding's partMedia must choose its type (OA31-078)."
            );
            obi["bindings"]["upload.api"]["data"]["partMedia"]["photo"] = json!("text/plain");
            let row = refresh(obi).await;
            assert!(
                row["message"]
                    .as_str()
                    .unwrap()
                    .contains("matches no declared contentType"),
                "{row}"
            );
        }
    }
}

#[tokio::test]
async fn fields_the_request_sets_are_disclosed_and_supplied_when_required() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let mut api = description(
            version,
            json!({"/record":{"put":{
                "operationId":"putRecord",
                "parameters":[
                    {"in":"header","name":"Accept-Encoding","schema":{"type":"string"}},
                    {"in":"header","name":"Content-Length","schema":{"type":"integer"}}
                ],
                "requestBody":{"required":true,"content":{"text/plain":{"schema":{"type":"string"}}}},
                "responses":empty()
            }}}),
            json!({}),
        );
        let data = sdk::source_data(&api, None);
        let result = sdk::result_json(&sdk::pulled(&OpenApi::default(), kind, &data).await);
        assert_eq!(
            result["additions"]["operations"]["putRecord"]["input"]["properties"],
            json!({"payload":{"type":"string"}})
        );
        assert_eq!(
            result["additions"]["bindings"]["putRecord.api"]["data"]["input"],
            json!({"body":"payload"})
        );
        let row = added(&result["report"], "putRecord");
        let disclosures = row["lossy"].as_array().unwrap();
        assert_eq!(disclosures.len(), 2, "{row}");
        for (index, name) in ["Accept-Encoding", "Content-Length"]
            .into_iter()
            .enumerate()
        {
            assert!(
                disclosures.iter().any(|note| {
                    note["reasonCode"] == "openbindings.openapi.parameter-not-sendable"
                        && note["details"] == json!({"in":"header","name":name,"rule":"OA31-104"})
                        && note["message"].as_str().unwrap().ends_with(&format!(
                            "\"{name}\": only the request itself sets that field (OA31-104)."
                        ))
                }),
                "{row}"
            );
            let parameter = &mut api["paths"]["/record"]["put"]["parameters"][index];
            parameter["required"] = json!(true);
            let checked = report(kind, &api).await;
            let row = added(&checked, "putRecord");
            assert!(
                row["lossy"].as_array().unwrap().iter().any(|notice| {
                    notice["reasonCode"] == "openbindings.openapi.parameter-supplied-or-ignored"
                        && notice["message"]
                            .as_str()
                            .unwrap()
                            .contains("the request supplies it (OA31-104)")
                }),
                "{row}"
            );
            api["paths"]["/record"]["put"]["parameters"][index]["required"] = json!(false);
        }
    }
}

#[tokio::test]
async fn pull_offers_a_cookie_header_a_content_coding_and_text_ranges_with_one_sentence_each() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let string = json!({"type":"string"});
        let api = description(
            version,
            json!({"/record/{id}":{"put":{
                "operationId":"putRecord",
                "parameters":[
                    {"in":"path","name":"id","required":true,"content":{"*/*":{"schema":string}}},
                    {"in":"header","name":"Cookie","required":true,"schema":string},
                    {"in":"header","name":"Content-Encoding","schema":{"type":"string","enum":["gzip","identity"]}}
                ],
                "requestBody":{"required":true,"content":{"text/plain":{"schema":string}}},
                "responses":empty()
            }}}),
            json!({}),
        );
        let data = sdk::source_data(&api, None);
        let result = sdk::result_json(&sdk::pulled(&OpenApi::default(), kind, &data).await);
        assert_eq!(
            result["additions"]["bindings"]["putRecord.api"]["data"]["input"],
            json!({
                "path":{"id":"id"},
                "header":{"Cookie":"Cookie","Content-Encoding":"Content-Encoding"},
                "body":"payload"
            })
        );
        let row = added(&result["report"], "putRecord");
        let mut seen: Vec<_> = row["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .map(|note| note["message"].as_str().unwrap())
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            [
                "The header parameter \"Content-Encoding\" must be gzip or identity when the body is text, JSON or a form (OA31-104).",
                "The path parameter \"id\" declares content under */*, which is read as text/plain (OA31-063).",
                "The value of the header parameter \"Cookie\" goes first in the Cookie field, before any cookie pairs (OA31-072).",
            ],
            "{row}"
        );
    }
}

#[tokio::test]
async fn a_parameter_pull_leaves_out_is_named_on_every_pull() {
    // An optional header parameter naming a field a header parameter cannot be sent as
    // (OA31-108) is left out of the input: the addition names it, and every pull, the
    // first and each later one, reports it excluded under its rule.
    let document = description(
        "3.1.2",
        json!({"/items": {"get": {
            "parameters": [
                {"name": "Connection", "in": "header", "schema": {"type": "string"}},
                {"name": "q", "in": "query", "schema": {"type": "string"}}
            ],
            "responses": empty()
        }}}),
        json!({}),
    );
    let data = sdk::source_data(&document, None);
    let first = sdk::pull_new(&OpenApi::default(), KIND_31, &data)
        .await
        .ok()
        .unwrap();
    let wire = sdk::result_json(&first.result);
    let entry = added(&wire["report"], "get_items");
    let loss = &entry["lossy"][0];
    assert_eq!(
        loss["reasonCode"],
        "openbindings.openapi.parameter-not-sendable"
    );
    assert_eq!(
        loss["details"],
        json!({"in": "header", "name": "Connection", "rule": "OA31-108"})
    );
    assert!(
        loss["message"].as_str().unwrap().starts_with(
            r#"The operation's input leaves out the optional header parameter "Connection":"#
        ),
        "{loss}"
    );
    assert!(wire["report"]["omitted"].as_array().unwrap().is_empty());
    let checked = sdk::pull_document(&OpenApi::default(), first.document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let report = &sdk::result_json(&checked.result)["report"];
    assert!(report["omitted"].as_array().unwrap().is_empty());
    let notice = &report["existing"][0]["notices"][0];
    assert_eq!(notice["code"], loss["reasonCode"]);
    assert_eq!(notice["details"], loss["details"]);
}

#[tokio::test]
async fn keys_do_not_depend_on_document_order_and_an_unused_operation_id_is_named() {
    // A component name that already fits the key grammar keeps it, whatever name a
    // sanitized one would have taken first; an exact operationId keeps its key, and one
    // that does not fit the grammar is named with the key it gave.
    let reference = |name: &str| json!({"$ref": format!("#/components/schemas/{name}")});
    let operation = |id: &str, name: &str| {
        json!({"get": {
            "operationId": id,
            "responses": {"200": {"description": "x", "content": {"application/json": {"schema": reference(name)}}}}
        }})
    };
    let object = json!({"type": "object", "properties": {"a": {"type": "string"}}});
    let make = |reversed: bool| {
        let mut schemas = vec![("Foo Bar", object.clone()), ("Foo_Bar", object.clone())];
        let mut paths = vec![
            ("/one", operation("get pet", "Foo Bar")),
            ("/two", operation("get_pet", "Foo_Bar")),
        ];
        if reversed {
            schemas.reverse();
            paths.reverse();
        }
        let text = |entries: Vec<(&str, Value)>| {
            entries
                .into_iter()
                .map(|(k, v)| format!("{}:{v}", json!(k)))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            r#"{{"openapi":"3.1.2","info":{{"title":"Order","version":"1"}},"servers":[{{"url":"https://order.example.test"}}],"paths":{{{}}},"components":{{"schemas":{{{}}}}}}}"#,
            text(paths),
            text(schemas)
        )
    };
    let mut seen = Vec::new();
    for reversed in [false, true] {
        let data = json!({"document": make(reversed)}).to_string();
        let result = sdk::pulled(&OpenApi::default(), KIND_31, &data).await;
        let wire = sdk::result_json(&result);
        let additions = &wire["additions"];
        assert_eq!(
            additions["operations"]["get_pet"]["output"],
            json!({"$ref": "#/schemas/Foo_Bar"}),
            "{wire}"
        );
        // `get pet` gives `get_pet`, which the exact `get_pet` keeps; its operation takes a
        // derived key, and the report says why.
        let key = wire["report"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["operation"].as_str().unwrap().to_owned())
            .find(|k| k.starts_with("get_one_"))
            .unwrap_or_else(|| panic!("{wire}"));
        let entry = added(&wire["report"], &key);
        let note = &entry["lossy"][0];
        assert_eq!(
            note["reasonCode"],
            "openbindings.openapi.operation-id-not-used"
        );
        assert!(
            note["message"].as_str().unwrap().contains(r#""get pet""#),
            "{note}"
        );
        seen.push(additions.clone());
    }
    assert_eq!(seen[0], seen[1]);
}

#[tokio::test]
async fn the_kind_descriptor_labels_what_this_implementation_refuses() {
    use openbindings_kind_description::{DescribeKindRequest, KindDescriptorExt};
    let described = OpenApi::default()
        .describe_kind(
            DescribeKindRequest::new(KIND_31).unwrap(),
            openbindings_kind_description::CancellationToken::new(),
        )
        .await
        .ok()
        .unwrap();
    let schema: Value =
        serde_json_compat::from_str(&described.source_data().unwrap().text()).unwrap();
    let document = &schema["properties"]["document"];
    assert!(
        document["description"]
            .as_str()
            .unwrap()
            .contains("JSON or YAML text")
    );
    assert_eq!(document["oneOf"][1]["title"], "JSON or YAML text");
    assert!(
        schema["properties"]["location"]["description"]
            .as_str()
            .unwrap()
            .contains("the host supplies the original document bytes at that URI")
    );
}

#[tokio::test]
async fn fastapi_form_members_keep_their_declared_constraints() {
    let nullable = json!({"anyOf": [{"type": "string"}, {"type": "null"}]});
    let document = description(
        "3.1.2",
        json!({
            "/upload": {"post": {
                "requestBody": {"required": true, "content": {"multipart/form-data": {"schema": {
                    "type": "object",
                    "properties": {"file": {"type": "string", "format": "binary"}, "alt_text": nullable},
                    "required": ["file"]
                }}}},
                "responses": empty()
            }},
            "/token": {"post": {
                "requestBody": {"required": true, "content": {"application/x-www-form-urlencoded": {"schema": {
                    "type": "object",
                    "properties": {
                        "grant_type": {"anyOf": [{"type": "string", "pattern": "^password$"}, {"type": "null"}]},
                        "username": {"type": "string"}
                    },
                    "required": ["username"]
                }}}},
                "responses": empty()
            }}
        }),
        json!({}),
    );
    let data = sdk::source_data(&document, None);
    let result = sdk::result_json(&sdk::pulled(&OpenApi::default(), KIND_31, &data).await);
    let report = &result["report"];
    added(report, "post_upload");
    let token = added(report, "post_token");
    assert!(token.get("lossy").is_none(), "{token}");
    let input = &result["additions"]["operations"]["post_token"]["input"];
    assert_eq!(
        input["properties"]["payload"]["properties"]["grant_type"],
        json!({"anyOf":[{"type":"string","pattern":"^password$"},{"type":"null"}]}),
        "{result}"
    );
}

#[tokio::test]
async fn a_binding_media_holding_a_wildcard_is_not_valid() {
    // OA31-024: `media` holds no `*`, so a structured-syntax wildcard is no media for a
    // binding, and the published binding-data schema says so too.
    let document = description(
        "3.1.2",
        json!({"/todo": {"post": {
            "requestBody": {"required": true, "content": {"application/*+json": {}}},
            "responses": empty()
        }}}),
        json!({}),
    );
    let data = sdk::source_data(&document, None);
    let request = sdk::request(
        KIND_31,
        &data,
        &json!({"path": "/todo", "method": "post", "media": "application/*+json"}),
        None,
    );
    match OpenApi::default().call_result(&request, None).await {
        Ok(Call::Refused(refusal)) => {
            assert_eq!(refusal.code(), "binding-data-invalid");
            assert!(
                refusal
                    .message()
                    .unwrap()
                    .contains("media is not a media type with no *")
            );
        }
        other => panic!("{other:?}"),
    }
    use openbindings_kind_description::{DescribeKindRequest, KindDescriptorExt};
    let described = OpenApi::default()
        .describe_kind(
            DescribeKindRequest::new(KIND_31).unwrap(),
            openbindings_kind_description::CancellationToken::new(),
        )
        .await
        .ok()
        .unwrap();
    let schema = described.binding_data().unwrap();
    for (media, valid) in [
        ("application/vnd.todo+json", true),
        ("application/*+json", false),
        ("multipart/form-data; Boundary=x", false),
    ] {
        let data = json!({"path": "/todo", "method": "post", "media": media}).to_string();
        assert_eq!(sdk::satisfies(&schema, &data), valid, "{media}");
    }
}

#[tokio::test]
async fn a_stale_binding_says_what_changed() {
    let document = |required: bool| {
        description(
            "3.1.2",
            json!({"/items": {"get": {
                "parameters": [
                    {"name": "q", "in": "query", "required": required, "schema": {"type": "string"}},
                    {"name": "page", "in": "query", "schema": {"type": "integer"}}
                ],
                "responses": empty()
            }}}),
            json!({}),
        )
    };
    let first = sdk::pull_new(
        &OpenApi::default(),
        KIND_31,
        &sdk::source_data(&document(false), None),
    )
    .await
    .ok()
    .unwrap();
    // The source now requires q and drops page.
    let mut changed = document(true);
    changed["paths"]["/items"]["get"]["parameters"]
        .as_array_mut()
        .unwrap()
        .pop();
    let mut obi: Value = serde_json_compat::from_str(&first.text()).unwrap();
    obi["sources"][sdk::SOURCE]["data"] =
        serde_json_compat::from_str(&sdk::source_data(&changed, None)).unwrap();
    let again = sdk::pull_document(
        &OpenApi::default(),
        sdk::conformant(&obi.to_string()),
        sdk::SOURCE,
    )
    .await
    .ok()
    .unwrap();
    let report = sdk::result_json(&again.result)["report"].clone();
    let entry = report["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == format!("get_items.{}", sdk::SOURCE))
        .cloned()
        .unwrap();
    assert_eq!(entry["status"], "stale", "{report}");
    assert_eq!(
        entry["message"],
        r#"The binding's data drops the member map slot "query page". The operation's input removes "/properties/page", requires "q" at "/required"."#
    );
}

#[tokio::test]
async fn nullable_binary_multipart_members_keep_null_in_openapi_30() {
    let doc = description(
        "3.0.4",
        json!({"/upload":{"post":{"operationId":"upload","requestBody":{"content":{
        "multipart/form-data":{"schema":{"type":"object","properties":{"file":{"type":"string","format":"binary","nullable":true}}}}
    }},"responses":empty()}}}),
        json!({}),
    );
    let result = sdk::result_json(
        &sdk::pulled(&OpenApi::default(), KIND_30, &sdk::source_data(&doc, None)).await,
    );
    assert_eq!(
        result["additions"]["operations"]["upload"]["input"]["properties"]["payload"]["properties"]
            ["file"],
        json!({"type":["string","null"],"contentEncoding":"base64"})
    );
}

#[tokio::test]
async fn legacy_identity_escapes_keep_their_literal_meaning() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let doc = description(
            version,
            json!({"/filter":{"get":{"operationId":"filter","parameters":[
            {"in":"query","name":"fastapi","schema":{"type":"string","pattern":r"^([A-Z0-9\_]+)$"}},
            {"in":"query","name":"aws","schema":{"type":"string","pattern":r"^arn[\/\:\-\_\.a-zA-Z0-9]+$"}},
            {"in":"query","name":"invalid","schema":{"type":"string","pattern":"["}}
        ],"responses":empty()}}}),
            json!({}),
        );
        let result = sdk::result_json(
            &sdk::pulled(&OpenApi::default(), kind, &sdk::source_data(&doc, None)).await,
        );
        let props = &result["additions"]["operations"]["filter"]["input"]["properties"];
        assert_eq!(props["fastapi"]["pattern"], "^([A-Z0-9_]+)$");
        assert_eq!(props["aws"]["pattern"], r"^arn[\/:\-_\.a-zA-Z0-9]+$");
        assert!(props["invalid"].get("pattern").is_none());
        assert!(
            added(&result["report"], "filter")["lossy"]
                .to_string()
                .contains("/paths/~1filter/get/parameters/2/schema/pattern")
        );
        assert!(
            added(&result["report"], "filter")["lossy"]
                .to_string()
                .contains("schema-not-projected")
        );
    }
}

#[tokio::test]
async fn an_ignored_response_media_key_is_named() {
    let doc = description(
        "3.1.0",
        json!({"/gz":{"get":{"responses":{"200":{"description":"ok","content":{"gzip":{}}}}}}}),
        json!({}),
    );
    let rows = report(KIND_31, &doc).await;
    let row = added(&rows, "get_gz");
    let notices = row["lossy"].as_array().unwrap();
    assert!(notices.iter().any(
        |n| n["reasonCode"] == "openbindings.openapi.content-key-ignored"
            && n["message"].as_str().unwrap().contains(r#""gzip""#)
    ));
}

#[tokio::test]
async fn array_cookies_are_offered_with_the_single_pair_rule() {
    let op = |required| json!({"get":{"parameters":[{"in":"cookie","name":"ids","required":required,"schema":{"$ref":"#/components/schemas/Ids"}}],"responses":empty()}});
    let doc = description(
        "3.1.0",
        json!({"/required":op(true),"/optional":op(false)}),
        json!({"schemas":{"Ids":{"type":"array","items":{"type":"integer"}}}}),
    );
    let report = report(KIND_31, &doc).await;
    assert_eq!(report["omitted"], json!([]));
    for key in ["get_required", "get_optional"] {
        let row = added(&report, key);
        let note = row["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["reasonCode"] == "openbindings.openapi.cookie-collection-not-sendable")
            .unwrap();
        assert_eq!(note["details"]["inputPointer"], "/ids");
    }
}

#[tokio::test]
async fn a_request_media_note_names_the_implicit_choice_and_the_other_media() {
    let doc = description(
        "3.1.2",
        json!({"/choice":{"post":{"requestBody":{"content":{"text/csv":{},"application/json":{}}},"responses":empty()}}}),
        json!({}),
    );
    let row = added(&report(KIND_31, &doc).await, "post_choice");
    let note = &row["lossy"][0];
    assert_eq!(
        note["reasonCode"],
        "openbindings.openapi.request-media-chosen"
    );
    assert_eq!(
        note["message"],
        r#"Pull chose "application/json" for the request body. The binding's media can also choose from "text/csv"."#
    );
    // A multipart type the kind excludes is left out of the choice, and named.
    let doc = description(
        "3.1.2",
        json!({"/choice":{"post":{"requestBody":{"content":{"multipart/mixed":{},"application/json":{}}},"responses":empty()}}}),
        json!({}),
    );
    let row = added(&report(KIND_31, &doc).await, "post_choice");
    assert_eq!(
        row["lossy"][0]["message"],
        r#"Pull chose "application/json" for the request body. The kind excludes "multipart/mixed" (OA31-073)."#
    );
}

#[tokio::test]
async fn a_sole_loopback_server_is_disclosed_on_addition_and_refresh() {
    const CODE: &str = "openbindings.openapi.loopback-server";
    let remote = Some("https://docs.example.test/spec?version=3");
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let provider = OpenApi::default();
        for (servers, location, expected) in [
            (
                json!([{"url":"http://localhost:8080/v1"}]),
                remote,
                Some("http://localhost:8080/v1"),
            ),
            (
                json!([{"url":"http://{host}/","variables":{"host":{"default":"127.9.8.7"}}}]),
                remote,
                Some("http://127.9.8.7/"),
            ),
            (
                json!([{"url":"http://[::1]/"}]),
                remote,
                Some("http://[::1]/"),
            ),
            (json!([{"url":"http://localhost/"}]), None, None),
            (
                json!([{"url":"http://localhost:8080/"}]),
                Some("http://127.1.2.3:9000/doc"),
                None,
            ),
            (
                json!([{"url":"http://localhost/"},{"url":"https://api.example.test/"}]),
                remote,
                None,
            ),
            (
                json!([{"url":"https://localhost.example.test/"}]),
                remote,
                None,
            ),
        ] {
            let doc = description(
                version,
                json!({"/items":{"get":{"servers":servers,"responses":empty()}}}),
                json!({}),
            );
            let run = sdk::pull_new(&provider, kind, &sdk::source_data(&doc, location))
                .await
                .ok()
                .unwrap();
            assert!(run.lossless());
            let result = sdk::result_json(&run.result);
            let checked = sdk::pull_document(&provider, run.document, sdk::SOURCE)
                .await
                .ok()
                .unwrap();
            let check = sdk::result_json(&checked.result);
            let message = expected.map(|base| format!("The only effective server for GET /items is {base}, on this machine, and the description came from https://docs.example.test. Context server.baseUrl sets another."));
            if let Some(base) = expected {
                let mut options = openbindings_openapi::Options::default();
                options.caller_base_url = false;
                let provider = OpenApi::new(options).unwrap();
                let pulled = sdk::pulled(&provider, kind, &sdk::source_data(&doc, location)).await;
                assert_eq!(
                    sdk::result_json(&pulled)["report"]["existing"][0]["notices"][0]["message"],
                    format!(
                        "The only effective server for GET /items is {base}, on this machine, and the description came from https://docs.example.test."
                    )
                );
            }
            for report in [result, check] {
                let source = report["report"]["existing"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|entry| entry["source"] == sdk::SOURCE);
                if let Some(expected) = &message {
                    let source = source.unwrap();
                    assert_eq!(source["status"], "current");
                    assert_eq!(
                        source["notices"],
                        json!([{"code":CODE,"message":expected,"details":{"targets":[{"method":"get","path":"/items"}]}}])
                    );
                } else {
                    assert!(source.is_none());
                }
            }
        }
    }
}

#[tokio::test]
async fn a_loopback_notice_lists_only_the_operations_that_elect_its_server() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let mut doc = description(
            version,
            json!({
                "/a":{"get":{"responses":empty()}},
                "/b":{"post":{"responses":empty()}},
                "/c":{"servers":[{"url":"https://api.example.test/"}],"get":{"responses":empty()}}
            }),
            json!({}),
        );
        doc["servers"] = json!([{"url":"http://localhost:8080/"}]);
        let data = sdk::source_data(&doc, Some("https://docs.example.test/spec"));
        let result = sdk::result_json(&sdk::pulled(&OpenApi::default(), kind, &data).await);
        let notices = result["report"]["existing"][0]["notices"]
            .as_array()
            .unwrap();
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0]["message"]
                .as_str()
                .unwrap()
                .contains("for 2 operations")
        );
        assert_eq!(
            notices[0]["details"]["targets"],
            json!([
                {"path":"/a","method":"get"},{"path":"/b","method":"post"}
            ])
        );
    }
}

#[tokio::test]
async fn a_host_like_relative_server_is_named() {
    let mut doc = description(
        "3.1.0",
        json!({"/items":{"get":{"responses":empty()}}}),
        json!({}),
    );
    doc["servers"] =
        json!([{"url":"api.example.test/api/v1"},{"url":"../v1"},{"url":"./api.test/v2"}]);
    for caller_base_url in [true, false] {
        let mut options = openbindings_openapi::Options::default();
        options.caller_base_url = caller_base_url;
        let pull = sdk::pulled(
            &OpenApi::new(options).unwrap(),
            KIND_31,
            &sdk::source_data(&doc, None),
        )
        .await;
        let row = added(&sdk::result_json(&pull)["report"], "get_items");
        let notes: Vec<_> = row["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["reasonCode"] == "openbindings.openapi.relative-server-url")
            .collect();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0]["message"]
                .as_str()
                .unwrap()
                .contains("api.example.test/api/v1")
        );
        assert_eq!(
            notes[0]["message"]
                .as_str()
                .unwrap()
                .ends_with(" Set context at \"/server/baseUrl\"."),
            caller_base_url
        );
    }
}

#[tokio::test]
async fn a_required_parameter_without_schema_or_content_is_a_groupable_exclusion() {
    let item = json!({"get":{"parameters":[{"in":"query","name":"yesterday","type":"string","required":true}],"responses":empty()}});
    let doc = description("3.0.4", json!({"/a":item,"/b":item}), json!({}));
    let rows = report(KIND_30, &doc).await;
    let a = omitted(&rows, "/paths/~1a/get");
    let b = omitted(&rows, "/paths/~1b/get");
    assert_eq!(a["status"], "excluded");
    assert_eq!(a["rule"], "OA31-023");
    assert_eq!(a["reasonCode"], b["reasonCode"]);
    assert_eq!(
        a["details"]["remedy"]["target"],
        "/paths/~1a/get/parameters/0"
    );
    assert_eq!(
        b["details"]["remedy"]["target"],
        "/paths/~1b/get/parameters/0"
    );
    assert!(
        a["message"]
            .as_str()
            .unwrap()
            .contains("neither schema nor content")
    );
}

#[tokio::test]
async fn only_an_effective_optional_parameter_without_a_representation_can_be_omitted() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let required = json!({"name":"q","in":"query","required":true,"type":"string"});
        let optional = json!({"name":"q","in":"query","type":"string"});
        let doc = description(
            version,
            json!({
                "/a":{"parameters":[required], "get":{"parameters":[optional], "responses":empty()}},
                "/b":{"parameters":[optional], "get":{"parameters":[required], "responses":empty()}},
                "/c":{"get":{"parameters":[optional, {"$ref":"#/components/parameters/absent"}], "responses":empty()}}
            }),
            json!({}),
        );
        let rows = report(kind, &doc).await;
        let note = &added(&rows, "get_a")["lossy"][0];
        assert_eq!(
            note["reasonCode"],
            "openbindings.openapi.parameter-not-sendable"
        );
        assert_eq!(
            note["details"],
            json!({"in":"query","name":"q","rule":"OA31-023","remedy":{"kind":"description","target":"/paths/~1a/get/parameters/0"}})
        );
        assert_eq!(
            note["message"],
            r#"The operation's input leaves out the optional query parameter "q": it declares neither schema nor content (OA31-023). Correct the description at "/paths/~1a/get/parameters/0"."#
        );
        for path in ["/paths/~1b/get", "/paths/~1c/get"] {
            assert_eq!(omitted(&rows, path)["status"], "excluded");
            assert_eq!(omitted(&rows, path)["rule"], "OA31-023");
        }
    }
}

#[tokio::test]
async fn a_response_media_choice_names_the_other_success_media() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let doc = description(
            version,
            json!({"/image":{"get":{"responses":{"200":{"description":"image","content":{"image/png":{},"text/plain":{}}}}}}}),
            json!({}),
        );
        let run = sdk::pull_new(&OpenApi::default(), kind, &sdk::source_data(&doc, None))
            .await
            .ok()
            .unwrap();
        let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
        obi["bindings"]["get_image.api"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("responseMedia");
        let refreshed = sdk::pull_document(
            &OpenApi::default(),
            sdk::conformant(&obi.to_string()),
            sdk::SOURCE,
        )
        .await
        .ok()
        .unwrap();
        let result = sdk::result_json(&refreshed.result);
        let row = &result["report"]["existing"][0];
        assert_eq!(
            row["notices"][0]["code"],
            "openbindings.openapi.response-media-chosen"
        );
        assert!(
            row["notices"][0]["message"]
                .as_str()
                .unwrap()
                .contains("image/png")
        );
        let entry = added(&sdk::result_json(&run.result)["report"], "get_image");
        assert!(entry["lossy"].as_array().unwrap().iter().any(|n| n["reasonCode"] == "openbindings.openapi.response-media-chosen" &&
            n["message"].as_str().unwrap().contains(r#"chose "text/plain" for successful response content. The other declared media are "image/png""#)));
    }
}

#[tokio::test]
async fn malformed_request_media_are_listed_beside_valid_keys() {
    let doc = description(
        "3.1.0",
        json!({"/a":{"post":{"requestBody":{"required":true,"content":{"audio/ogg":{},"codecs=opus":{},"text/plain; utf-8":{},"video/mp4":{}}},"responses":empty()}}}),
        json!({}),
    );
    let rows = report(KIND_31, &doc).await;
    let row = added(&rows, "post_a");
    let notices = row["lossy"].as_array().unwrap();
    for key in ["codecs=opus", "text/plain; utf-8"] {
        assert!(
            notices.iter().any(
                |n| n["reasonCode"] == "openbindings.openapi.content-key-ignored"
                    && n["message"].as_str().unwrap().contains(key)
            ),
            "{row}"
        );
    }
    assert!(notices.iter().any(
        |n| n["reasonCode"] == "openbindings.openapi.request-media-chosen"
            && n["message"].as_str().unwrap().contains("audio/ogg")
    ));
}

#[tokio::test]
async fn a_required_constant_header_names_its_value() {
    let mut doc = description(
        "3.1.0",
        json!({"/a":{"get":{"parameters":[{"in":"header","name":"X-Api-Version","required":true,"schema":{"enum":["2"]}}],"responses":empty()}}}),
        json!({}),
    );
    let row = added(&report(KIND_31, &doc).await, "get_a");
    assert!(row["lossy"].as_array().unwrap().iter().any(|n| {
        n["reasonCode"] == "openbindings.openapi.parameter-bound-as-constant"
            && n["message"]
                .as_str()
                .unwrap()
                .contains(r#""X-Api-Version" as the constant "2""#)
    }));
    let long = "A".repeat(512);
    doc["paths"]["/a"]["get"]["parameters"][0]["schema"]["enum"] = json!([long]);
    let held = sdk::pull_new(&OpenApi::default(), KIND_31, &sdk::source_data(&doc, None))
        .await
        .ok()
        .unwrap();
    let result = sdk::result_json(&held.result);
    let row = added(&result["report"], "get_a");
    let note = row["lossy"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["reasonCode"] == "openbindings.openapi.parameter-bound-as-constant")
        .unwrap();
    assert!(
        note["message"]
            .as_str()
            .unwrap()
            .contains("514 bytes of JSON")
    );
    assert_eq!(
        result["additions"]["bindings"]["get_a.api"]["data"]["input"]["header"]["X-Api-Version"]["const"],
        long
    );
}

#[tokio::test]
async fn unresolved_schema_references_explain_the_schema_location_and_base() {
    let result = |schema: Value| json!({"get":{"responses":{"200":{"description":"ok","content":{"application/json":{"schema":schema}}}}}});
    let doc = description(
        "3.1.2",
        json!({
            "/legacy":result(json!({"$ref":"#/components/schemas/A/definitions/value"})),
            "/relative":result(json!({"$id":"https://example.test/schemas/A","$ref":"#/components/schemas/A"}))
        }),
        json!({"schemas":{"A":{"definitions":{"value":{"type":"string"}}}}}),
    );
    let rows = report(KIND_31, &doc).await;
    let legacy = added(&rows, "get_legacy");
    assert!(
        legacy
            .to_string()
            .contains("2020-12 keeps schemas under $defs"),
        "{legacy}"
    );
    let relative = added(&rows, "get_relative");
    assert!(
        relative
            .to_string()
            .contains("https://example.test/schemas/A#/components/schemas/A"),
        "{relative}"
    );
}

#[tokio::test]
async fn colliding_paths_name_their_counterpart() {
    let path_item = |name: &str, id: &str| json!({"get":{"operationId":id,"parameters":[{"in":"path","name":name,"required":true,"schema":{"type":"string"}}],"responses":empty()}});
    let doc = description(
        "3.1.2",
        json!({
            "/pets/{a}":path_item("a","first"), "/pets/{b}":path_item("b","second"),
            "/my%20files":{"get":{"operationId":"encoded","responses":empty()}},
            "/literal/%2e/foo":{"get":{"responses":empty()}}
        }),
        json!({}),
    );
    let rows = report(KIND_31, &doc).await;
    for id in ["first", "second"] {
        let row = added(&rows, id);
        let notice = row["lossy"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["reasonCode"] == "openbindings.openapi.path-template-shared")
            .unwrap();
        let msg = notice["message"].as_str().unwrap();
        for part in ["/pets/{a}", "/pets/{b}"] {
            assert!(msg.contains(part), "{msg}");
        }
    }
    // What the notices disclose: one request answers to both paths, and the escaped path is
    // sent as it is written.
    assert!(
        added(&rows, "encoded")["lossy"]
            .to_string()
            .contains("/my%20files")
    );
    let src = wire::source(KIND_31, &doc, None);
    for (path, input, target) in [
        ("/pets/{a}", r#"{"path":{"a":"1"}}"#, "/pets/1"),
        ("/pets/{b}", r#"{"path":{"b":"1"}}"#, "/pets/1"),
        ("/my%20files", "{}", "/my%20files"),
    ] {
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        wire::call(&provider, &src, path, "get", &[input], None)
            .await
            .unwrap();
        assert_eq!(
            seen.borrow()[0].target,
            format!("https://disclosures.example.test{target}")
        );
    }
    assert!(
        omitted(&rows, "/paths/~1literal~1%2e~1foo/get")["message"]
            .as_str()
            .unwrap()
            .contains("%2e")
    );
}

#[tokio::test]
async fn styled_inputs_only_offer_sendable_nested_members() {
    for (kind, version) in [(KIND_30, "3.0.4"), (KIND_31, "3.1.2")] {
        let controls = json!({"type":"object","additionalProperties":false,"properties":{"categories":{"type":"array","items":{"type":"string"}}}});
        let paths = json!({"/items":{"post":{"operationId":"items","parameters":[
            {"in":"query","name":"properties","schema":{"type":"array","items":{"$ref":"#/components/schemas/Filter"}}},
            {"in":"query","name":"filter","style":"deepObject","explode":true,"schema":{"$ref":"#/components/schemas/Filter"}},
            {"in":"query","name":"keys","schema":{"type":"array","items":{"type":"string"}}}
        ],"requestBody":{"content":{"application/x-www-form-urlencoded":{
            "schema":{"type":"object","properties":{"controls":controls,"open":{"$ref":"#/components/schemas/Filter"}}},
            "encoding":{"controls":{"style":"deepObject","explode":true},"open":{"style":"deepObject","explode":true}}
        }}},"responses":empty()}}});
        let api = description(
            version,
            paths,
            json!({"schemas":{"Filter":{"type":"object","properties":{"service":{"type":"object"},"id":{"type":"string"}}}}}),
        );
        let result = sdk::result_json(
            &sdk::pulled(&OpenApi::default(), kind, &sdk::source_data(&api, None)).await,
        );
        let props = &result["additions"]["operations"]["items"]["input"]["properties"];
        assert_eq!(
            props["properties"],
            json!({"type":"array","items":{"$ref":"#/schemas/Filter"}})
        );
        assert_eq!(
            props["keys"],
            json!({"type":"array","items":{"type":"string"}})
        );
        assert_eq!(props["filter"], json!({"$ref":"#/schemas/Filter"}));
        assert_eq!(props["payload"]["properties"]["controls"], controls);
        assert_eq!(props["payload"]["properties"]["open"], props["filter"]);
        assert_eq!(
            result["additions"]["schemas"]["Filter"]["properties"]["service"],
            json!({"type":"object"})
        );
        let data = &result["additions"]["bindings"]["items.api"]["data"];
        assert_eq!(
            data["arrayFormat"],
            json!({"query":{"filter":"brackets","properties":"brackets"},"body":{"controls":"brackets","open":"brackets"}})
        );
        sdk::assert_refused(
            kind,
            &api,
            data,
            &json!({"filter":{"a[":1}}),
            "parameter-value-unsendable",
        )
        .await;
    }
}

#[tokio::test]
async fn an_operation_that_holds_a_reference_names_what_it_points_to() {
    // OA31-023 ignores the field. OA31-006 allows a refusal where nothing else describes the call.
    for (kind, version) in [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.0"),
    ] {
        let mut api = description(
            version,
            json!({
                "/jobs/{id}":{"get":{"$ref":"jobs.yaml#/list","summary":"Lists jobs"}},
                "/private":{"get":{"$ref":"https://reader:secret@docs.example.test/a@b.yaml#/list"}},
                "/number":{"get":{"$ref":5}},
                "/beside":{"get":{"operationId":"beside","$ref":"jobs.yaml#/list","responses":empty()}},
                "/numbered":{"get":{"operationId":"numbered","$ref":5,"parameters":[],"responses":empty()}},
                "/other":{"get":{"operationId":"other","responses":empty()}}
            }),
            json!({}),
        );
        if kind == KIND_20 {
            let api = api.as_object_mut().unwrap();
            for key in ["openapi", "servers", "components"] {
                api.remove(key);
            }
            api.insert("swagger".into(), json!(version));
            api.insert("host".into(), json!("disclosures.example.test"));
            api.insert("schemes".into(), json!(["https"]));
        }
        let report = report(kind, &api).await;
        for (path, shown) in [
            ("/jobs/{id}", r#"holds "$ref": "jobs.yaml#/list""#),
            (
                "/private",
                r#"holds "$ref": "https://docs.example.test/a@b.yaml#/list""#,
            ),
            ("/number", r#"holds a "$ref""#),
        ] {
            let target = format!("/paths/{}/get", path.replace('/', "~1"));
            let row = omitted(&report, &target);
            assert_eq!(row["status"], "implementation-unsupported", "{row}");
            assert_eq!(row["details"]["class"], "notSupported", "{row}");
            assert_eq!(row["details"]["declaration"], format!("{target}/$ref"));
            assert_eq!(
                row["reasonCode"],
                "openbindings.openapi.operation-description-unavailable"
            );
            assert_eq!(
                row["message"],
                format!(
                    "The Operation Object {shown}, which OpenAPI does not define there. It declares no parameters, request body or responses beside it, so this implementation does not call it (OA31-006). Correct the description at \"{target}/$ref\"."
                ),
                "{version}"
            );
            let request = sdk::request(
                kind,
                &sdk::source_data(&api, None),
                &json!({"path": path, "method": "get"}),
                None,
            );
            let Call::Refused(refusal) = OpenApi::default()
                .call_result(&request, None)
                .await
                .unwrap()
            else {
                panic!("{version} {path} was called");
            };
            assert_eq!(refusal.code(), "operation-description-unavailable");
            assert_eq!(
                refusal.class(),
                Some(openbindings_openapi::RefusalClass::NotSupported)
            );
        }
        for (name, shown) in [
            ("beside", r#"holds "$ref": "jobs.yaml#/list""#),
            ("numbered", r#"holds a "$ref""#),
        ] {
            let row = added(&report, name);
            let notes = row["lossy"].as_array().unwrap();
            let note = notes
                .iter()
                .find(|n| n["reasonCode"] == "openbindings.openapi.operation-reference-ignored")
                .unwrap_or_else(|| panic!("{version} {name} has no note: {row}"));
            assert_eq!(
                note["message"],
                format!(
                    "The Operation Object {shown}, which OpenAPI does not define there. A call ignores it and what it points to (OA31-023). Correct the description at \"/paths/~1{name}/get/$ref\"."
                )
            );
        }
        let other = added(&report, "other").to_string();
        assert!(!other.contains("operation-reference-ignored"), "{other}");
    }
}

#[tokio::test]
async fn a_whole_query_under_a_range_is_read_as_a_parameter_is() {
    for (range, text) in [("*/*", true), ("text/*", true), ("application/*", false)] {
        let api = description(
            "3.2.0",
            json!({"/items":{"get":{"parameters":[{"in":"querystring","name":"filter","content":{(range):{}}}],"responses":empty()}}}),
            json!({}),
        );
        let report = report(KIND_32, &api).await;
        // `*/*` and `text/*` are text, and any other range is malformed (OA32-014).
        if text {
            let said = &report["added"][0]["lossy"][0]["message"];
            let cause = format!("content under {range}, which is read as text/plain (OA31-063)");
            assert!(said.as_str().unwrap().contains(&cause), "{report}");
            continue;
        }
        let row = omitted(&report, "/paths/~1items/get");
        assert_eq!(row["rule"], "OA31-023", "{row}");
        let cause = format!("media range \"{range}\" where content requires a media type");
        assert!(row["message"].as_str().unwrap().contains(&cause), "{row}");
    }
}

#[tokio::test]
async fn malformed_content_parameters_name_the_declaration_and_allow_a_complete_pull() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        for (content, schema, cause) in [
            (
                json!({"application/*":{}}),
                false,
                r#"media range "application/*""#,
            ),
            (
                json!({"*/*; charset=utf-8":{}}),
                false,
                r#"media range "*/*; charset=utf-8""#,
            ),
            (
                json!({"application/*+json":{}}),
                false,
                r#"media range "application/*+json""#,
            ),
            (json!({"text/plain":{}}), true, "both schema and content"),
            (json!({}), true, "declares both schema and content"),
            (json!(null), true, "declares both schema and content"),
            (json!({}), false, "declares no media type in content"),
            (
                json!({"text/plain":{},"application/json":{}}),
                false,
                "more than one media type",
            ),
        ] {
            let mut param = json!({"in":"query","name":"filter","content":content});
            if schema {
                param["schema"] = json!({});
            }
            let document = description(
                version,
                json!({"/items":{"get":{"parameters":[param],"responses":empty()}}}),
                json!({}),
            );
            let pulled = sdk::pull_new(
                &OpenApi::default(),
                kind,
                &sdk::source_data(&document, None),
            )
            .await
            .unwrap();
            let row = omitted(
                &sdk::result_json(&pulled.result)["report"],
                "/paths/~1items/get",
            );
            assert_eq!(row["status"], "excluded", "{row}");
            assert_eq!(row["rule"], "OA31-023");
            assert_eq!(
                row["reasonCode"],
                "openbindings.openapi.parameter-declaration-unusable"
            );
            let message = row["message"].as_str().unwrap();
            assert!(
                message.contains(r#"query parameter "filter""#) && message.contains(cause),
                "{row}"
            );
            // Only a fault in content itself lists its keys.
            let keys = content.as_object().filter(|_| !schema);
            for key in keys.into_iter().flat_map(|map| map.keys()) {
                assert!(message.contains(key), "{row}");
            }
            let remedy = &row["details"]["remedy"];
            assert_eq!(remedy["kind"], "description", "{row}");
            assert!(
                remedy["target"]
                    .as_str()
                    .unwrap()
                    .starts_with("/paths/~1items/get/parameters/0"),
                "{row}"
            );
            assert!(pulled.complete());
        }
    }
}

#[tokio::test]
async fn an_omission_explains_the_unusable_effective_servers() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let document = description(
            version,
            json!({"/agent":{"get":{"servers":[
            {"url":"https://{agent_url}","variables":{"agent_url":{"default":"agent.test?q"}}},
            {"url":"https://example.test/{unknown}"}
        ],"responses":empty()}}}),
            json!({}),
        );
        let row = omitted(&report(kind, &document).await, "/paths/~1agent/get");
        let message = row["message"].as_str().unwrap();
        assert!(
            message.contains(r#"The server "https://{agent_url}" cannot be used: its URL with its defaults holds a query (OA31-090)."#),
            "{message}"
        );
        assert!(
            message.contains("https://example.test/{unknown}") && message.contains("OA31-089"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn pull_discloses_the_chosen_format_for_each_query_style() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let mut parameters: Vec<_> = ["form", "spaceDelimited", "pipeDelimited", "deepObject"]
            .into_iter()
            .map(|style| json!({
                "name":style,"in":"query","style":style,"explode":style=="deepObject",
                "schema":{"type":"object","properties":{"sort":{"type":"array","items":{"type":"string"}},"page":{"type":"integer"}}}
            }))
            .collect();
        parameters.push(json!({"in":"query","name":"tag","schema":{
            "type":"string","properties":{"sort":{"type":"array","items":{"type":"string"}}}
        }}));
        let document = description(
            version,
            json!({"/pages":{"get":{"operationId":"pages","parameters":parameters,"responses":empty()}}}),
            json!({}),
        );
        let pulled = sdk::pulled(
            &OpenApi::default(),
            kind,
            &sdk::source_data(&document, None),
        )
        .await;
        let result = sdk::result_json(&pulled);
        let added = added(&result["report"], "pages");
        let notes = added["lossy"].as_array().unwrap();
        assert!(
            notes
                .iter()
                .all(|n| n["details"]["inputPointer"] != "/tag/sort")
        );
        for style in ["form", "spaceDelimited", "pipeDelimited", "deepObject"] {
            let note = notes
                .iter()
                .find(|n| n["details"]["remedy"]["target"] == format!("/arrayFormat/query/{style}"))
                .unwrap();
            assert_eq!(
                note["reasonCode"],
                "openbindings.openapi.array-format-chosen"
            );
            assert_eq!(
                note["message"],
                format!(
                    r#"Pull chose the array format brackets for the query field "{style}" (OA31-059). The binding's arrayFormat can also choose indices, repeat, comma."#
                )
            );
            assert_eq!(
                result["additions"]["operations"]["pages"]["input"]["properties"][style]["properties"]
                    ["sort"],
                json!({"type":"array","items":{"type":"string"}})
            );
        }
        let binding = &result["additions"]["bindings"]["pages.api"]["data"];
        sdk::assert_refused(
            kind,
            &document,
            binding,
            &json!({"deepObject":{"a[":1}}),
            "parameter-value-unsendable",
        )
        .await;
    }
}

#[tokio::test]
async fn schema_cookies_disclose_unsendable_collections() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let params = json!([
            {"name":"sid","in":"cookie","schema":{}},
            {"name":"user","in":"cookie","schema":{"type":"string"}},
            {"name":"data","in":"cookie","content":{"application/json":{"schema":{}}}}
        ]);
        let doc = description(
            version,
            json!({"/pages":{"get":{"operationId":"pages","parameters":params,"responses":empty()}}}),
            json!({}),
        );
        let provider = OpenApi::default();
        let first = sdk::pull_new(&provider, kind, &sdk::source_data(&doc, None))
            .await
            .unwrap();
        let add = added(&sdk::result_json(&first.result)["report"], "pages");
        let next = sdk::pull_document(&provider, first.document, sdk::SOURCE)
            .await
            .unwrap();
        let checked = &sdk::result_json(&next.result)["report"]["existing"][0];
        for (notes, field) in [(&add["lossy"], "reasonCode"), (&checked["notices"], "code")] {
            let notes: Vec<_> = notes
                .as_array()
                .unwrap()
                .iter()
                .filter(|note| note[field] == "openbindings.openapi.cookie-collection-not-sendable")
                .collect();
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0]["details"]["inputPointer"], "/sid");
            assert!(
                notes[0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("OA31-072, OA31-133")
            );
        }
    }
}

#[tokio::test]
async fn a_required_path_parameter_needs_one_concrete_content_type() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let target = |key: &str| {
            json!({"delete":{"parameters":[{
            "in":"path","name":"id","required":true,"content":{(key):{"schema":{"type":"string"}}}
        }],"responses":empty()}})
        };
        let doc = description(
            version,
            json!({
                "/reports/{id}":target("application/*"), "/ok/{id}":target("application/json; charset=utf-8")
            }),
            json!({}),
        );
        let data = sdk::source_data(&doc, None);
        let rows = report(kind, &doc).await;
        let bad = omitted(&rows, "/paths/~1reports~1{id}/delete");
        assert_eq!(bad["rule"], "OA31-023");
        assert_eq!(bad["status"], "excluded");
        added(&rows, "delete_ok_id");
        let request = sdk::request(
            kind,
            &data,
            &json!({"path":"/reports/{id}", "method":"delete"}),
            None,
        );
        use sdk::{Call, TestCall};
        let Ok(Call::Refused(refusal)) = OpenApi::default().call_result(&request, None).await
        else {
            panic!("expected a declaration refusal");
        };
        assert_eq!(refusal.code(), "parameter-declaration-unusable");
        assert_eq!(
            refusal.class(),
            Some(openbindings_openapi::RefusalClass::Unusable)
        );
        assert_eq!(refusal.message(), bad["message"].as_str());
    }
}

#[tokio::test]
async fn simple_headers_narrow_nested_values_and_forms_offer_an_array_choice() {
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let schema = json!({"type":"object","properties":{"sort":{"type":"array","items":{"type":"string"}},"page":{"type":"integer"}}});
        let mut required = schema.clone();
        required["required"] = json!(["sort"]);
        let doc = description(
            version,
            json!({
                "/pages":{"post":{"operationId":"pages","parameters":[{"in":"header","name":"Page","schema":schema}],
                    "requestBody":{"content":{"application/x-www-form-urlencoded":{
                        "schema":{"type":"object","properties":{"filter":schema}},
                        "encoding":{"filter":{"style":"form"}}
                    }}},"responses":empty()}},
                "/required":{"get":{"parameters":[{"in":"query","name":"page","required":true,"style":"form","schema":required}],"responses":empty()}}
            }),
            json!({}),
        );
        let result = sdk::result_json(
            &sdk::pulled(&OpenApi::default(), kind, &sdk::source_data(&doc, None)).await,
        );
        assert_eq!(result["report"]["omitted"], json!([]));
        assert_eq!(
            result["additions"]["bindings"]["get_required.api"]["data"]["arrayFormat"],
            json!({"query":{"page":"brackets"}})
        );
        let entry = added(&result["report"], "pages");
        {
            let pointer = "/Page/sort";
            assert!(
                entry["lossy"].as_array().unwrap().iter().any(
                    |note| note["details"]["inputPointer"] == pointer
                        && note["reasonCode"] == "openbindings.openapi.style-member-not-sendable"
                        && note["message"]
                            .as_str()
                            .unwrap()
                            .contains("which its style cannot write")
                ),
                "{entry}"
            );
        }
        let input = &result["additions"]["operations"]["pages"]["input"]["properties"];
        assert!(input["Page"].to_string().contains(r#""sort":false"#));
        assert_eq!(
            input["payload"]["properties"]["filter"]["properties"]["sort"],
            schema["properties"]["sort"]
        );
        assert_eq!(
            result["additions"]["bindings"]["pages.api"]["data"]["arrayFormat"],
            json!({"body":{"filter":"brackets"}})
        );
    }
}

#[tokio::test]
async fn form_schema_diagnostics_distinguish_invalid_sites_from_unsupported_dialects() {
    use openbindings_openapi::RefusalClass;
    let cases = [
        (
            "impossible",
            json!(false),
            "admits no JSON type",
            "/properties/field",
            "OA31-079",
        ),
        (
            "contradiction",
            json!({"allOf":[{"type":"string"},{"type":"integer"}]}),
            "admits no JSON type",
            "/properties/field",
            "OA31-079",
        ),
        (
            "broken",
            json!({"$ref":"#/x-missing"}),
            "#/x-missing",
            "/properties/field/$ref",
            "OA31-023",
        ),
        (
            "misplaced",
            json!({"$schema":"https://json-schema.org/draft/2020-12/schema","type":"string"}),
            "misplaced dialect",
            "/properties/field/$schema",
            "OA31-079",
        ),
        (
            "dialect",
            json!({"$id":"https://forms.example.test/field","$schema":"https://example.test/other-dialect","type":"string"}),
            "cannot inspect the effective form schema dialect",
            "/properties/field/$schema",
            "",
        ),
        (
            "type",
            json!({"type":"unexpected"}),
            "unexpected",
            "/properties/field/type",
            "OA31-079",
        ),
        (
            "composedType",
            json!({"allOf":[{"type":"unexpected"}]}),
            "unexpected",
            "/properties/field/allOf/0/type",
            "OA31-079",
        ),
    ];
    for (name, field, cause, pointer, rule) in cases {
        let path = format!("/{name}");
        let doc = description(
            "3.1.2",
            json!({
                path.clone(): {"post":{"operationId":name,"responses":empty(),"requestBody":{"required":true,
                    "content":{"multipart/form-data":{"schema":{"type":"object","properties":{"field":field}}}}}}},
                "/valid": {"get":{"responses":empty()}}
            }),
            json!({}),
        );
        let data = sdk::source_data(&doc, None);
        let provider = OpenApi::default();
        let request = sdk::request(
            KIND_31,
            &data,
            &json!({"path":path,"method":"post", "input":{"body":"payload"}}),
            None,
        );
        let input = sdk::value(&json!({"payload":{"field":"eA=="}}));
        let Ok(Call::Refused(refusal)) = provider.call_result(&request, Some(&input)).await else {
            panic!("{name} must refuse");
        };
        let message = refusal.message().unwrap();
        assert!(
            message.contains(cause) && message.contains(pointer),
            "{message}"
        );
        let result = sdk::pulled(&provider, KIND_31, &data).await;
        let wire = sdk::result_json(&result);
        added(&wire["report"], "get_valid");
        let row = omitted(&wire["report"], &format!("/paths/~1{name}/post"));
        assert!(row["message"].as_str().unwrap().contains(cause), "{row}");
        if name == "dialect" {
            assert_eq!(refusal.class(), Some(RefusalClass::NotSupported));
            assert_eq!(row["status"], "implementation-unsupported");
            assert!(row.get("rule").is_none());
            assert!(!result.report().is_complete());
            assert!(!message.contains("Correct the description"));
        } else {
            assert!(result.report().is_complete(), "{row}");
            assert_eq!(refusal.class(), Some(RefusalClass::Unusable));
            assert_eq!(row["rule"], rule);
        }
    }
}

#[tokio::test]
async fn a_pull_offers_a_30_form_whose_member_has_a_type_list() {
    // OA30-017: a member's own contentType types its part, whatever its `type` holds. Without
    // one the list leaves no media type, so pull offers the form without that member, says
    // so, and offers no form that needs it.
    let form = |encoded: bool, required: Value| {
        let mut media = json!({"schema": {"type": "object", "required": required, "properties": {
            "meta": {"$ref": "#/components/schemas/Listed"}, "note": {"type": "string"}}}});
        if encoded {
            media["encoding"] = json!({"meta": {"contentType": "application/json"}});
        }
        json!({"post": {"responses": empty(),
            "requestBody": {"required": true, "content": {"multipart/form-data": media}}}})
    };
    let doc = description(
        "3.0.3",
        json!({
            "/typed": form(true, json!(["meta"])),
            "/bare": form(false, json!(["note"])),
            "/needed": form(false, json!(["meta"]))
        }),
        json!({"schemas": {"Listed": {"type": ["string", "null"]}}}),
    );
    let data = sdk::source_data(&doc, None);
    let result = sdk::result_json(&sdk::pulled(&OpenApi::default(), KIND_30, &data).await);
    let rows = &result["report"];
    let operations = &result["additions"]["operations"];
    let members = |name: &str| &operations[name]["input"]["properties"]["payload"]["properties"];
    added(rows, "post_typed");
    assert!(members("post_typed").get("meta").is_some(), "{operations}");
    let bare = added(rows, "post_bare");
    assert!(members("post_bare").get("meta").is_none(), "{operations}");
    assert!(members("post_bare").get("note").is_some(), "{operations}");
    let note = bare["lossy"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|note| note["reasonCode"] == "openbindings.openapi.form-member-not-sendable");
    let note = note.unwrap_or_else(|| panic!("{bare}"));
    assert_eq!(
        note["message"],
        "The form member \"meta\" was omitted. Its schema gives no default media type, and its Encoding Object no contentType (OA30-017). Correct the description at \"/components/schemas/Listed\"."
    );
    assert_eq!(
        note["details"]["remedy"],
        remedy("description", "/components/schemas/Listed")
    );
    let needed = omitted(rows, "/paths/~1needed/post");
    let message = needed["message"].as_str().unwrap();
    assert!(
        message.contains("meta") && message.contains("(OA30-017)"),
        "{message}"
    );
    assert_eq!(
        needed["details"]["remedy"],
        remedy("description", "/components/schemas/Listed")
    );
}

/// The report of a later pull over a source and one binding, `target`, with `data`.
async fn recheck(kind: &str, document: &Value, data: &Value) -> Value {
    let source = sdk::source_data(document, None);
    let obi = sdk::document(kind, Some(&source), Some(&data.to_string()));
    let pulled = sdk::pull_document(&OpenApi::default(), obi, sdk::SOURCE).await;
    let report = &sdk::result_json(&pulled.ok().unwrap().result)["report"];
    report["existing"][0].clone()
}

/// What a call of `binding` refuses with, before any request.
async fn refusal(kind: &str, document: &Value, binding: &Value, input: &Value) -> Refusal {
    let request = sdk::request(kind, &sdk::source_data(document, None), binding, None);
    match OpenApi::default()
        .call_result(&request, Some(&sdk::value(input)))
        .await
    {
        Ok(Call::Refused(refusal)) => refusal,
        other => panic!("{other:?}"),
    }
}

fn remedy(kind: &str, target: &str) -> Value {
    json!({"kind": kind, "target": target})
}

#[tokio::test]
async fn an_absent_additional_method_is_named_as_the_binding_wrote_it() {
    let doc = description(
        "3.2.0",
        json!({"/a": {"additionalOperations": {"SELECT": {"responses": empty()}}}}),
        json!({}),
    );
    for (path, message, target) in [
        (
            "/a",
            r#"The Path Item at "/a" declares no additional method named "select". It declares "SELECT" (OA32-013). Correct binding data at "/additionalMethod"."#,
            "/additionalMethod",
        ),
        (
            "/b",
            r#"The source has no operation at path "/b" and additional method "select". Correct binding data at "/path"."#,
            "/path",
        ),
    ] {
        let data = json!({"path": path, "additionalMethod": "select"});
        let row = recheck(KIND_32, &doc, &data).await;
        assert_eq!(row["status"], "unmatched", "{row}");
        assert_eq!(row["message"], message);
        assert_eq!(row["details"]["remedy"], remedy("bindingData", target));
        let refused = refusal(KIND_32, &doc, &data, &json!({})).await;
        assert_eq!(refused.code(), "target-absent");
        assert_eq!(refused.message(), Some(message));
    }
}

#[tokio::test]
async fn an_unreadable_path_item_is_not_a_missing_additional_method() {
    let doc = description(
        "3.2.0",
        json!({"/bad": 10, "/ref": {"$ref": 10}}),
        json!({}),
    );
    for (path, message, target) in [
        (
            "/bad",
            r#"The Path Item at "/bad" could not be read. Correct the description at "/paths/~1bad"."#,
            "/paths/~1bad",
        ),
        (
            "/ref",
            r#"The Path Item reference for "/ref" must be a string (OA31-023). Correct the description at "/paths/~1ref/$ref"."#,
            "/paths/~1ref/$ref",
        ),
    ] {
        let data = json!({"path": path, "additionalMethod": "SELECT"});
        let row = recheck(KIND_32, &doc, &data).await;
        assert_eq!(row["status"], "unassessed", "{row}");
        let refused = refusal(KIND_32, &doc, &data, &json!({})).await;
        assert_eq!(refused.code(), "target-absent");
        assert_eq!(refused.message(), Some(message));
        // A host reads this as a fault of the description, not as a binding without a target.
        let step = refused.remedy();
        assert_eq!((step.kind(), step.target()), ("description", target));
    }
}

#[tokio::test]
async fn a_dialect_outside_a_resource_root_has_one_cause_in_every_composition() {
    let schema = |dialect: &str| json!({"$schema": dialect, "type": "object", "properties": {"a": {"type": "string"}}});
    let read = schema("https://json-schema.org/draft/2020-12/schema");
    for (name, form) in [
        ("allOf", json!({"allOf": [read]})),
        ("anyOf", json!({"type": "object", "anyOf": [read]})),
    ] {
        let doc = description(
            "3.1.2",
            json!({"/x": {"post": {"responses": empty(), "requestBody": {"required": true,
                "content": {"application/x-www-form-urlencoded": {"schema": form}}}}}}),
            json!({}),
        );
        let pointer = format!(
            "/paths/~1x/post/requestBody/content/application~1x-www-form-urlencoded/schema/{name}/0/$schema"
        );
        let row = omitted(&report(KIND_31, &doc).await, "/paths/~1x/post");
        assert_eq!(row["status"], "excluded", "{row}");
        assert_eq!(row["rule"], "OA31-079");
        assert_eq!(
            row["reasonCode"],
            "openbindings.openapi.request-body-dialect-unusable"
        );
        assert_eq!(row["details"]["remedy"], remedy("description", &pointer));
        let message = row["message"].as_str().unwrap();
        assert!(message.contains("misplaced dialect"), "{message}");
        assert!(!message.contains("does not read"), "{message}");
    }
}

#[tokio::test]
async fn a_malformed_servers_declaration_is_named_with_its_place() {
    let doc = description(
        "3.1.2",
        json!({
            "/p": {"servers": {"url": "x"}, "get": {"responses": empty()}},
            "/o": {"get": {"servers": [{"description": "no url"}], "responses": empty()}}
        }),
        json!({}),
    );
    let rows = report(KIND_31, &doc).await;
    for (path, at, why) in [
        ("/p", "/paths/~1p/servers", "is not an array"),
        (
            "/o",
            "/paths/~1o/get/servers/0",
            "is not a Server Object with a string url",
        ),
    ] {
        let message = format!(
            r#"The servers declaration at "{at}" {why} (OA31-023). Correct the description at "{at}"."#
        );
        let row = omitted(&rows, &format!("/paths/~1{}/get", &path[1..]));
        assert_eq!(row["message"], message);
        assert_eq!(row["details"]["remedy"], remedy("description", at));
        let data = json!({"path": path, "method": "get"});
        let refused = refusal(KIND_31, &doc, &data, &json!({})).await;
        assert_eq!(refused.code(), "operation-description-unavailable");
        assert_eq!(refused.message(), Some(message.as_str()));
    }
}

#[tokio::test]
async fn a_cyclic_path_item_reference_says_that_it_is_cyclic() {
    let doc = description(
        "3.1.2",
        json!({"/c": {"$ref": "#/paths/~1d"}, "/d": {"$ref": "#/paths/~1c"}}),
        json!({}),
    );
    let data = json!({"path": "/c", "method": "get"});
    let row = recheck(KIND_31, &doc, &data).await;
    let refused = refusal(KIND_31, &doc, &data, &json!({})).await;
    for message in [row["message"].as_str().unwrap(), refused.message().unwrap()] {
        assert!(
            message.contains("leads into a reference cycle"),
            "{message}"
        );
        assert!(!message.contains("resolve"), "{message}");
    }
}

#[tokio::test]
async fn a_member_whose_content_type_is_a_range_asks_for_part_media_in_one_sentence() {
    let cause = r#"The form member "pic" cannot be sent: its contentType is a list or range, so the binding's partMedia must choose its type (OA31-078)."#;
    for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
        let doc = description(
            "3.1.2",
            json!({"/x": {"post": {"responses": empty(), "requestBody": {"content": {media: {
                "schema": {"type": "object", "properties": {"a": {"type": "string"}, "pic": {"type": "string"}}},
                "encoding": {"pic": {"contentType": "image/*"}}
            }}}}}}),
            json!({}),
        );
        let offered = added(&report(KIND_31, &doc).await, "post_x");
        // The same notice tells the author of an existing binding.
        let data = json!({"path": "/x", "method": "post", "input": {"body": "body"}});
        let existing = recheck(KIND_31, &doc, &data).await;
        for (notices, code) in [
            (&offered["lossy"], "reasonCode"),
            (&existing["notices"], "code"),
        ] {
            let notice = notices
                .as_array()
                .into_iter()
                .flatten()
                .find(|note| note[code] == "openbindings.openapi.part-media-required")
                .unwrap_or_else(|| panic!("{media}: {notices}"));
            assert_eq!(notice["message"], cause);
            assert_eq!(
                notice["details"]["remedy"],
                remedy("bindingData", "/partMedia/pic")
            );
        }
        // The call that sends the member refuses with the same reason.
        let refused = refusal(KIND_31, &doc, &data, &json!({"body": {"pic": "AAAA"}})).await;
        assert_eq!(refused.code(), "body-unsendable");
        let (_, reason) = cause.split_once(": ").unwrap();
        assert!(refused.message().unwrap().ends_with(reason), "{refused}");
        // A concrete choice settles it.
        let mut chosen = data.clone();
        chosen["partMedia"] = json!({"pic": "image/png"});
        let settled = recheck(KIND_31, &doc, &chosen).await;
        assert!(
            !settled.to_string().contains("part-media-required"),
            "{settled}"
        );
    }
}

#[tokio::test]
async fn part_media_is_asked_for_only_where_a_call_is_refused_without_it() {
    let string = json!({"type": "string"});
    let typed = |pic: Value| json!({"type": "object", "properties": {"a": string, "pic": pic}});
    let url = "application/x-www-form-urlencoded";
    let multipart = "multipart/form-data";
    let pattern = json!({"type": "object", "properties": {"a": string}, "patternProperties": {"^pic$": string}});
    let list = "application/json, application/problem+json";
    let base64 = json!({"type": "string", "contentEncoding": "base64"});
    let null = json!({"type": "null"});
    let cases = [
        // Both types write the same field, so the list needs no choice.
        (KIND_31, url, typed(string.clone()), list, json!("A"), false),
        // A null member contributes nothing.
        (
            KIND_31,
            url,
            typed(null.clone()),
            "image/*",
            json!(null),
            false,
        ),
        (
            KIND_31,
            multipart,
            typed(null),
            "image/*",
            json!(null),
            false,
        ),
        (
            KIND_31,
            multipart,
            typed(base64),
            "image/*",
            json!("QQ=="),
            true,
        ),
        (
            KIND_32,
            url,
            pattern.clone(),
            "image/*",
            json!("QQ=="),
            true,
        ),
        (KIND_32, multipart, pattern, "image/*", json!("QQ=="), true),
    ];
    let expected = cases.clone().map(|case| (case.5, false, case.5));
    let mut seen = Vec::new();
    for (kind, media, schema, types, sent, _) in cases {
        let doc = description(
            if kind == KIND_31 { "3.1.2" } else { "3.2.0" },
            json!({"/x": {"post": {"responses": empty(), "requestBody": {"content": {media: {
                "schema": schema, "encoding": {"pic": {"contentType": types}}
            }}}}}}),
            json!({}),
        );
        let offered = added(&report(kind, &doc).await, "post_x").to_string();
        let data = json!({"path": "/x", "method": "post", "input": {"body": "body"}});
        let request = sdk::request(kind, &sdk::source_data(&doc, None), &data, None);
        let input = sdk::value(&json!({"body": {"a": "x", "pic": sent}}));
        let refused = match OpenApi::default().call_result(&request, Some(&input)).await {
            Ok(Call::Refused(why)) => why.message().unwrap().contains("partMedia must choose"),
            Ok(Call::Sent) => false,
            other => panic!("{other:?}"),
        };
        seen.push((
            offered.contains("part-media-required"),
            // A part that waits for a choice is not also said to be sent as encoded text.
            offered.contains("part-transfer-encoding"),
            refused,
        ));
    }
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn a_form_whose_only_member_needs_a_choice_is_not_offered() {
    let form = json!({"schema": {"type": "object", "properties": {"pic": {"type": "string"}}},
        "encoding": {"pic": {"contentType": "image/*"}}});
    for media in ["multipart/form-data", "application/x-www-form-urlencoded"] {
        let doc = description(
            "3.1.2",
            json!({
                "/alone": {"post": {"responses": empty(), "requestBody": {"required": true, "content": {media: form}}}},
                "/text": {"post": {"responses": empty(), "requestBody": {"required": true, "content": {
                    media: form, "text/plain": {"schema": {"type": "string"}}
                }}}}
            }),
            json!({}),
        );
        let data = sdk::source_data(&doc, None);
        let result = sdk::result_json(&sdk::pulled(&OpenApi::default(), KIND_31, &data).await);
        let row = omitted(&result["report"], "/paths/~1alone/post");
        assert_eq!(
            row["reasonCode"],
            "openbindings.openapi.form-content-type-unusable"
        );
        assert_eq!(
            row["details"]["remedy"],
            remedy("bindingData", "/partMedia/pic")
        );
        let added = &result["additions"]["bindings"]["post_text.api"]["data"];
        assert_eq!(added["media"], "text/plain", "{added}");
    }
}

#[tokio::test]
async fn a_form_member_the_kind_rules_out_states_its_rule_and_no_other_implementation() {
    let string = json!({"type": "string"});
    let form = |name: &str, types: &str| {
        json!({"multipart/form-data": {
            "schema": {"type": "object", "properties": {name: string}},
            "encoding": {name: {"contentType": types}}
        }})
    };
    for (content, why, limit) in [
        (
            form("pïc", "text/plain"),
            "its part name contains a character outside printable ASCII (OA31-082)",
            false,
        ),
        (
            form("pic", "text/plain; charset=iso-8859-1"),
            "its media type names a charset other than utf-8 or us-ascii (OA31-074)",
            false,
        ),
        (
            form("pic", "application/json; charset=us-ascii"),
            "its contentType names a charset other than UTF-8, which the client does not write",
            true,
        ),
    ] {
        let doc = description(
            "3.1.2",
            json!({
                "/optional": {"post": {"responses": empty(), "requestBody": {"content": content}}},
                "/required": {"post": {"responses": empty(), "requestBody": {"required": true, "content": content}}}
            }),
            json!({}),
        );
        let at = |path: &str| format!("/paths/~1{path}/post/requestBody/content");
        let other = remedy("implementation", "the declared form");
        let rows = report(KIND_31, &doc).await;
        let row = omitted(&rows, "/paths/~1required/post");
        let change = remedy("description", &at("required"));
        assert_eq!(
            row["details"]["remedy"],
            if limit { other.clone() } else { change }
        );
        let entry = added(&rows, "post_optional");
        let note = &entry["lossy"][0];
        let none = Value::Null;
        assert_eq!(
            note["details"]["remedy"],
            if limit { other } else { none },
            "{entry}"
        );
        for message in [&row["message"], &note["message"]] {
            assert!(message.as_str().unwrap().contains(why), "{message}");
        }
        // A saved binding that sends the body names the same place.
        let data = json!({"path": "/optional", "method": "post", "input": {"body": "payload"}});
        let saved = recheck(KIND_31, &doc, &data).await;
        assert_eq!(saved["status"], "unassessed", "{saved}");
        let change = remedy("description", &at("optional"));
        let other = remedy("implementation", "the declared request body");
        assert_eq!(
            saved["details"]["remedy"],
            if limit { other } else { change }
        );
    }
}

#[tokio::test]
async fn the_output_map_is_named_only_for_a_header_it_can_carry() {
    let without =
        "The success responses declare headers, which the operation's output does not carry.";
    let cookie = "The operation's output leaves out the declared headers and the cookie that Set-Cookie sets (OA31-123).";
    let only = "The operation's output never carries the cookie that Set-Cookie sets (OA31-123).";
    let step = " The binding's output map can add headers at /output/header.";
    let key = " No declared cookie API key can send the cookie back.";
    let mut seen = Vec::new();
    for names in [
        vec!["X-Trace", "Content-Encoding"],
        vec!["Content-Length"],
        vec!["X-Trace", "Set-Cookie"],
        vec!["Content-Length", "Set-Cookie"],
        vec!["Set-Cookie"],
    ] {
        let mut headers = json!({});
        for name in names {
            headers[name] = json!({"schema": {"type": "string"}});
        }
        let doc = description(
            "3.1.2",
            json!({"/h": {"get": {"responses": {"200": {"description": "ok", "headers": headers}}}}}),
            json!({}),
        );
        let entry = added(&report(KIND_31, &doc).await, "get_h").clone();
        let note = &entry["lossy"][0];
        let message = note["message"].as_str().unwrap().to_owned();
        seen.push((message, note["details"]["remedy"].clone()));
    }
    let mapped = remedy("bindingData", "/output/header");
    assert_eq!(
        seen,
        [
            (format!("{without}{step}"), mapped.clone()),
            (without.to_owned(), Value::Null),
            (format!("{cookie}{step}{key}"), mapped),
            (format!("{cookie}{key}"), Value::Null),
            (format!("{only}{key}"), Value::Null),
        ]
    );
}

#[tokio::test]
async fn a_notice_states_a_step_only_where_a_declared_part_needs_one() {
    let string = json!({"type": "string"});
    let parameter = |place: &str, name: &str, required: bool| json!({"in": place, "name": name, "required": required, "schema": string});
    let doc = description(
        "3.1.2",
        json!({
            "/d/{id}": {"get": {"operationId": "bad id", "security": [{"Key": []}], "parameters": [
                parameter("path", "id", true),
                parameter("query", "key", true),
                {"in": "header", "name": "X-V", "required": true, "schema": {"const": "2"}},
                {"in": "header", "name": "X-N", "schema": {"type": "object", "properties": {"o": {"type": "object"}, "n": string}}},
                parameter("header", "Connection", false),
                parameter("header", "Accept", false),
                parameter("header", "a b", false)
            ], "responses": empty(), "callbacks": {"done": {}}}},
            "/d/{other}": {"put": {"operationId": "put", "parameters": [parameter("path", "other", true)], "responses": {
                "200": {"description": "text", "headers": {"X-Trace": {"schema": string}}, "content": {"text/xml": {"schema": {"type": "object"}}}}
            }}},
            "/form": {"post": {"operationId": "form", "responses": empty(), "requestBody": {"content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {"f": {"type": "string", "contentEncoding": "base64"}}}
            }}}}},
            "/mixed": {"post": {"operationId": "mixed", "responses": empty(), "requestBody": {"content": {"multipart/mixed": {}}}}},
            "/empty": {"post": {"operationId": "empty", "responses": empty(), "requestBody": {"content": {}}}},
            "/text": {"post": {"operationId": "text", "responses": empty(), "requestBody": {"content": {"text/plain": {"schema": {"type": "object"}}}}}}
        }),
        json!({"securitySchemes": {"Key": {"type": "apiKey", "in": "query", "name": "key"}}}),
    );
    let rows = report(KIND_31, &doc).await;
    let mut seen: Vec<_> = rows["added"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row["lossy"].as_array().into_iter().flatten())
        .map(|note| {
            let remedy = &note["details"]["remedy"];
            let message = note["message"].as_str().unwrap();
            let step = ["Correct ", "Set context", "Use an implementation"]
                .iter()
                .any(|step| message.contains(step));
            let code = note["reasonCode"].as_str().unwrap();
            (
                code.trim_start_matches("openbindings.openapi."),
                step,
                remedy["target"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            // The description is right and the binding can be called: nothing to do.
            ("callbacks-not-represented", false, ""),
            ("file-name-not-given", false, "/input/filename/f"),
            ("operation-id-not-used", false, ""),
            ("parameter-bound-as-constant", false, ""),
            ("parameter-credential", false, ""),
            // "Connection" is the kind's rule, and "a b" is a name no request can carry.
            ("parameter-not-sendable", false, ""),
            (
                "parameter-not-sendable",
                true,
                "/paths/~1d~1{id}/get/parameters/6/name"
            ),
            ("parameter-supplied-or-ignored", false, ""),
            ("part-transfer-encoding", false, ""),
            ("path-template-shared", false, ""),
            ("path-template-shared", false, ""),
            // The kind excludes multipart/mixed, and an empty content map declares no body.
            ("request-body-not-sendable", false, ""),
            (
                "request-body-not-sendable",
                true,
                "/paths/~1empty/post/requestBody/content"
            ),
            // An offer in the message's own words.
            ("response-headers-not-projected", false, "/output/header"),
            ("response-schema-not-projected", false, ""),
            ("style-member-not-sendable", false, ""),
            // The body is sent as a string and the schema admits none, so one of them is wrong.
            (
                "text-body-type",
                true,
                "/paths/~1text/post/requestBody/content"
            ),
        ],
        "{rows}"
    );
}

#[tokio::test]
async fn a_pull_cannot_assume_an_election_when_an_external_scheme_is_missing() {
    let doc = description(
        "3.2.0",
        json!({"/a":{"get":{
            "security":[{"https://docs.example.test/auth.json#/components/securitySchemes/external":[]},{}],
            "responses":empty()
        }}}),
        json!({}),
    );
    let rows = report(KIND_32, &doc).await;
    let row = omitted(&rows, "/paths/~1a/get");
    assert_eq!(
        row["details"]["remedy"],
        remedy("resource", "https://docs.example.test/auth.json")
    );
}
