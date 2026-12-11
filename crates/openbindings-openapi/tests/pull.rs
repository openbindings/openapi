//! Pull: what one source offers, as additions to the original document and a report of
//! what was added, what is already there and what was left out.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_openapi::{ErrorKind, KIND_31, OpenApi, Options, ResourceInput};
use openbindings_source_pull::{PullError, PullRequest, SourcePullerExt};
use sdk::Pulled;
use sdk::{Call, TestCall};
use serde_json_compat::{Value, json};

const LOCATION: &str = "https://descriptions.example.invalid/root.json";
fn data(text: &str) -> String {
    json!({"document": text, "location": LOCATION}).to_string()
}
async fn pulled(provider: &OpenApi, text: &str) -> Pulled {
    sdk::pull_new(provider, KIND_31, &data(text))
        .await
        .ok()
        .unwrap()
}
async fn pull_error(provider: &OpenApi, data: &str) -> openbindings_openapi::Error {
    sdk::pull(provider, sdk::empty(KIND_31, data), sdk::SOURCE)
        .await
        .err()
        .map(sdk::operational)
        .unwrap()
}

#[tokio::test]
async fn a_pull_adds_to_the_document_and_leaves_its_source_unchanged() {
    let provider = OpenApi::default();
    let input = data(include_str!("fixtures/parcels/parcels.json"));
    let document = sdk::conformant(&format!(
        r#"{{"openbindings":"0.2.0","name":"Parcels","operations":{{}},"sources":{{"user_source":{{"kind":"{KIND_31}","data":{input},"x-kept":true}}}}}}"#
    ));
    let result = sdk::pull_document(&provider, document.clone(), "user_source")
        .await
        .ok()
        .unwrap();
    // Every schema the parcels description declares is carried, so nothing is lossy.
    assert!(result.complete());
    assert!(result.lossless());
    let source = result.document.source("user_source").unwrap();
    assert_eq!(source.data().unwrap().text(), input);
    assert_eq!(
        source.value().text(),
        document.source("user_source").unwrap().value().text()
    );
    assert_eq!(result.document.name(), Some("Parcels"));
    // Every added binding names the pulled source, and the original stays as it was.
    for binding in result.document.bindings().unwrap() {
        assert_eq!(binding.source_key(), "user_source");
    }
    assert!(document.bindings().is_none());
    // A cancelled pull adds nothing.
    let cancelled = openbindings_source_pull::CancellationToken::new();
    cancelled.cancel();
    let failure = provider
        .pull_source(PullRequest::new(document.clone(), "user_source"), cancelled)
        .await
        .err()
        .unwrap();
    assert!(matches!(failure, PullError::Cancelled));
    // A key naming no source fails before the provider reads anything.
    assert!(
        provider
            .pull_source(
                PullRequest::new(document, "elsewhere"),
                openbindings_source_pull::CancellationToken::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_resource_remains_unknown_and_known_gaps_are_not_exclusions() {
    let provider = OpenApi::default();
    let result = pulled(&provider, include_str!("fixtures/parcels/mounted.json")).await;
    assert!(!result.exhaustive());
    let report = sdk::result_json(&result.result)["report"].clone();
    assert_eq!(
        report["limitation"]["code"],
        "openbindings.openapi.inventory-incomplete"
    );
    assert!(!result.complete());
    let mut api: Value =
        serde_json_compat::from_str(include_str!("fixtures/parcels/parcels.json")).unwrap();
    // A mutualTLS alternative is a known gap of this implementation, not a kind exclusion.
    api["paths"]["/parcels"]["post"]["security"] = json!([{"Mtls": []}]);
    api["components"]["securitySchemes"]["Mtls"] = json!({"type": "mutualTLS"});
    let result = pulled(&provider, &api.to_string()).await;
    assert!(result.exhaustive());
    assert!(!result.complete());
    let omitted = sdk::omissions(&result.result);
    assert!(
        omitted
            .iter()
            .any(|(_, status, _)| status == "implementation-unsupported")
    );
    assert!(omitted.iter().all(|(_, status, _)| status != "excluded"));
    assert!(!sdk::added(&result.result).is_empty());
}

#[tokio::test]
async fn fresh_nested_resources_preserve_mounts_and_reference_bases() {
    let mut options = Options::default();
    options.resources = vec![
        ResourceInput::at(
            "https://descriptions.example.invalid/fragments/parts.json",
            include_bytes!("fixtures/parcels/nested-parts.json").as_slice(),
        )
        .unwrap(),
        ResourceInput::at(
            "https://descriptions.example.invalid/fragments/parameters.json",
            include_bytes!("fixtures/parcels/nested-parameters.json").as_slice(),
        )
        .unwrap(),
    ];
    let provider = OpenApi::new(options).unwrap();
    let result = pulled(
        &provider,
        include_str!("fixtures/parcels/nested-entry.json"),
    )
    .await;
    assert!(result.exhaustive());
    assert_eq!(result.targets(), 2);
    assert!(result.complete());
    let paths: std::collections::BTreeSet<_> = result
        .document
        .bindings()
        .unwrap()
        .into_iter()
        .map(|b| {
            b.data()
                .unwrap()
                .get("path")
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        paths,
        std::collections::BTreeSet::from([
            "/mounted/{parcelId}".into(),
            "/alternate/{parcelId}".into()
        ])
    );
}

#[tokio::test]
async fn exact_kind_patch_admission_and_carrier_boundaries() {
    let provider = OpenApi::default();
    for patch in ["3.1.0", "3.1.1", "3.1.2", "3.1.999"] {
        let text = include_str!("fixtures/parcels/parcels.json").replace("3.1.2", patch);
        assert_eq!(pulled(&provider, &text).await.targets(), 3);
    }
    for data in [
        "null",
        "{}",
        r#"{"document":{}}"#,
        r#"{"document":null}"#,
        r#"{"document":"{}","surprise":true}"#,
    ] {
        sdk::rejection(&provider, KIND_31, data).await;
        assert!(
            sdk::pull(&provider, sdk::empty(KIND_31, data), sdk::SOURCE)
                .await
                .is_err()
        );
    }
    // Data that repeats a member name is rejected; no conformant document carries it.
    let repeated = r#"{"document":"{}","document":"{}"}"#;
    sdk::rejection(&provider, KIND_31, repeated).await;
    assert!(!sdk::is_conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"api":{{"kind":"{KIND_31}","data":{repeated}}}}}}}"#
    )));
    let input = data(include_str!("fixtures/parcels/parcels.json"));
    let error = sdk::pull(
        &provider,
        sdk::empty("some-other-kind", &input),
        sdk::SOURCE,
    )
    .await
    .err()
    .map(sdk::operational)
    .unwrap();
    assert_eq!(error.code(), "unsupported-kind");
    let absent = sdk::conformant(&format!(
        r#"{{"openbindings":"0.2.0","operations":{{}},"sources":{{"api":{{"kind":"{KIND_31}"}}}}}}"#
    ));
    let error = sdk::pull(&provider, absent, sdk::SOURCE)
        .await
        .err()
        .map(sdk::operational)
        .unwrap();
    assert_eq!(error.code(), "missing-source-data");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}

#[tokio::test]
async fn inherited_metadata_is_charged_and_source_limit_has_an_exact_boundary() {
    let url = format!("https://example.invalid/{}", "x".repeat(8192));
    let paths: serde_json_compat::Map<_, _> = (0..8)
        .map(|n| {
            (
                format!("/n{n}"),
                json!({"get":{"responses":{"204":{"description":"empty"}}}}),
            )
        })
        .collect();
    let text = json!({"openapi":"3.1.2","info":{"title":"Budget","version":"1"},"servers":[{"url":url}],"paths":paths}).to_string();
    // The inherited list is charged once, not once for each of the eight operations
    // inheriting it, which would spend this budget twice over.
    let mut options = Options::default();
    options.result_bytes = 32768;
    pulled(&OpenApi::new(options.clone()).unwrap(), &text).await;
    // A budget below what the one list retains still stops the analysis.
    options.result_bytes = 8192;
    let failure = pull_error(&OpenApi::new(options).unwrap(), &data(&text)).await;
    assert_eq!(failure.code(), "result-limit");
    let bytes = data(&text).len();
    for (limit, accepted) in [(bytes, true), (bytes - 1, false)] {
        let mut options = Options::default();
        options.source_bytes = limit;
        let provider = OpenApi::new(options).unwrap();
        assert_eq!(
            sdk::pull_new(&provider, KIND_31, &data(&text))
                .await
                .is_ok(),
            accepted
        );
    }
}

#[tokio::test]
async fn response_profiles_and_ambiguous_mounts_have_truthful_reports() {
    /// Each target's report status: `represented`, followed by `lossy` when the addition
    /// discloses a loss, or the omission's status.
    async fn statuses(api: Value) -> Vec<String> {
        let result = pulled(&OpenApi::default(), &api.to_string()).await;
        let mut statuses = vec![];
        for added in sdk::added(&result.result) {
            statuses.push("represented".to_owned());
            if added.get("lossy").is_some() {
                statuses.push("lossy".to_owned());
            }
        }
        statuses.extend(
            sdk::omissions(&result.result)
                .into_iter()
                .map(|(_, status, _)| status),
        );
        statuses
    }
    let base = json!({"openapi":"3.1.2","info":{"title":"Profiles","version":"1"},"servers":[{"url":"https://example.invalid"}],"paths":{"/x":{"get":{"responses":{"204":{"description":"empty"}}}}}});
    let mut empty = base.clone();
    empty["paths"]["/x"]["get"]["responses"] = json!({"201":{"description":"created"}});
    assert_eq!(statuses(empty).await, ["represented"]);
    // A declared error response is an outcome, not part of the operation's output, which
    // no `failure` maps: nothing is lost.
    let mut errors = base.clone();
    errors["paths"]["/x"]["get"]["responses"]["404"] =
        json!({"description":"problem","content":{"application/problem+json":{}}});
    assert_eq!(statuses(errors).await, ["represented"]);
    // Success declarations never exclude an operation. Headers never become values, so
    // declared success headers are disclosed as projection loss; a success media type
    // without a schema loses nothing.
    let mut headers = base.clone();
    headers["paths"]["/x"]["get"]["responses"] = json!({"200":{"description":"listed","headers":{"X-Total-Count":{"schema":{"type":"integer"}}},"content":{"text/csv":{}}}});
    assert_eq!(statuses(headers).await, ["represented", "lossy"]);
    let mut media = base.clone();
    media["paths"]["/x"]["get"]["responses"] = json!({"200":{"description":"image","content":{"image/png":{}}},"default":{"description":"problem","content":{"application/problem+json":{}}}});
    assert_eq!(statuses(media).await, ["represented"]);
    let mut ambiguous = base.clone();
    ambiguous["components"] = json!({"pathItems":{"Shared":base["paths"]["/x"].clone()}});
    ambiguous["paths"]["/x"]["$ref"] = json!("#/components/pathItems/Shared");
    // OA31-028 makes such a Path Item unusable: a kind rule leaves its targets out.
    assert!(statuses(ambiguous).await.contains(&"excluded".to_owned()));
    let mut unicode = base;
    let route = unicode["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/x")
        .unwrap();
    unicode["paths"]["/雪~s"] = route;
    assert_eq!(statuses(unicode).await, ["represented", "lossy"]);
}

#[tokio::test]
async fn absent_and_repeated_operation_ids_are_not_binding_identity_or_effects() {
    use std::{cell::Cell, rc::Rc};
    let mut api: Value =
        serde_json_compat::from_str(include_str!("fixtures/parcels/parcels.json")).unwrap();
    for path in api["paths"].as_object_mut().unwrap().values_mut() {
        for method in ["get", "post"] {
            if let Some(op) = path.get_mut(method) {
                op["operationId"] = json!("same");
            }
        }
    }
    let entries = Rc::new(Cell::new(0));
    let recorded = entries.clone();
    let provider = OpenApi::default().with_transport(
        move |_: dynamic_openapi_client::transport::PreparedRequest,
              _: dynamic_openapi_client::Cancellation| {
            recorded.set(recorded.get() + 1);
            std::future::pending::<dynamic_openapi_client::Outcome>()
        },
    );
    let result = sdk::pull_new(&provider, KIND_31, &data(&api.to_string()))
        .await
        .ok()
        .unwrap();
    assert_eq!(result.targets(), 3);
    assert_eq!(result.document.operations().len(), 3);
    assert_eq!(result.document.bindings().unwrap().len(), 3);
    assert_eq!(entries.get(), 0);
    // This is robustness evidence only. Duplicate operationId violates upstream
    // uniqueness; the pull does not assert source conformance.
}

#[tokio::test]
async fn proposed_contracts_keep_verdicts_with_explicit_diagnostics() {
    use openbindings::{ExternalSchemas, ValueOutcome};
    use openbindings_json_schema_evaluator::DefaultEvaluator;

    // Source schema references are disclosed as projection loss, never copied
    // into the proposed input contract, even when statically defective.
    for (version, kind) in [("3.0.4", openbindings_openapi::KIND_30), ("3.1.2", KIND_31)] {
        let api = json!({
            "openapi": version,
            "servers": [{"url": "https://example.invalid"}],
            "paths": {"/items": {"post": {
                "requestBody": {"required": true, "content": {"application/json": {
                    "schema": {"$ref": "#/missing"}
                }}},
                "responses": {"204": {"description": "empty"}}
            }}}
        });
        let result = sdk::pull_new(&OpenApi::default(), kind, &data(&api.to_string()))
            .await
            .ok()
            .unwrap();
        assert!(sdk::added(&result.result)[0].get("lossy").is_some());
        let operations = result.document.operations();
        let contract = operations[0]
            .input()
            .expect("proposed operations declare an input contract")
            .prepare(&DefaultEvaluator::new(), &ExternalSchemas::default())
            .expect("the proposed input contract prepares");
        // One prepared contract answers both the cheap check and an explanation.
        for explain in [false, true] {
            let check = |value: &str| {
                let value = JsonValue::parse(value).unwrap();
                if explain {
                    contract.explain(&value)
                } else {
                    contract.evaluate(&value)
                }
            };
            assert!(matches!(
                check(r#"{"payload":null}"#),
                ValueOutcome::Satisfies
            ));
            let ValueOutcome::Fails {
                message,
                problems,
                problems_complete,
            } = check("{}")
            else {
                panic!("missing payload must fail");
            };
            // The SDK's fixed, value-free wording; an explanation is complete here.
            assert_eq!(message, "value does not satisfy the schema");
            assert_eq!(problems_complete, explain);
            if explain {
                assert_eq!(problems.len(), 1);
            } else {
                assert!(problems.is_empty());
            }
        }
    }
}

// The encoded additions are bounded by `Options.result_bytes`, as analysis is. Schemas a
// pull relocates count, so a large shared schema can exceed the bound alone.
#[tokio::test]
async fn additions_beyond_the_result_budget_fail() {
    let properties: serde_json_compat::Map<_, _> = (0..2000)
        .map(|n| {
            (
                format!("field{n:04}"),
                json!({"type": "string", "description": "x".repeat(32)}),
            )
        })
        .collect();
    let text = json!({"openapi":"3.1.2","info":{"title":"Wide","version":"1"},
        "servers":[{"url":"https://wide.example.invalid"}],
        "paths":{"/wide":{"get":{"responses":{"200":{"description":"wide",
            "content":{"application/json":{"schema":{"$ref":"#/components/schemas/Wide"}}}}}}}},
        "components":{"schemas":{"Wide":{"type":"object","properties":properties}}}})
    .to_string();
    let mut options = Options::default();
    options.result_bytes = 64 << 10;
    let provider = OpenApi::new(options).unwrap();
    let error = sdk::pull(&provider, sdk::empty(KIND_31, &data(&text)), sdk::SOURCE)
        .await
        .err()
        .map(sdk::operational)
        .unwrap();
    assert_eq!(error.code(), "pull-result-limit");
    assert_eq!(error.kind(), ErrorKind::Limit);
    let pulled = pulled(&OpenApi::default(), &text).await;
    assert!(pulled.document.schema("Wide").is_some());
}

#[tokio::test]
async fn a_path_with_a_literal_dot_segment_is_left_out_and_its_binding_refused() {
    let get = json!({"get": {"responses": {"204": {"description": "empty"}}}});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Dot segments", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {
            "/a/../b": get,
            "/./x": get,
            "/items/..": get,
            "/{id}/../c": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                "responses": {"204": {"description": "empty"}}
            }},
            // Dots inside a segment, or beside a template, are not dot segments.
            "/v1.2/..x/.{id}": {"get": {
                "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                "responses": {"204": {"description": "empty"}}
            }},
            "/ok": get
        }
    })
    .to_string();
    let result = pulled(&OpenApi::default(), &document).await;
    let reason = "openbindings.openapi.path-dot-segment-unusable".to_owned();
    let mut omitted = sdk::omissions(&result.result);
    omitted.sort();
    assert_eq!(
        omitted,
        [
            "/paths/~1.~1x/get",
            "/paths/~1a~1..~1b/get",
            "/paths/~1items~1../get",
            "/paths/~1{id}~1..~1c/get",
        ]
        .map(|target| (target.to_owned(), "excluded".to_owned(), reason.clone()))
    );
    assert!(sdk::binding_for(&result.result, "/ok", "get").is_some());
    assert!(sdk::binding_for(&result.result, "/v1.2/..x/.{id}", "get").is_some());
    // Every call of such a binding refuses before any request.
    let entered = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = entered.clone();
    let provider = OpenApi::default().with_transport(
        move |_: dynamic_openapi_client::transport::PreparedRequest,
              _: dynamic_openapi_client::Cancellation| {
            count.set(count.get() + 1);
            std::future::pending::<dynamic_openapi_client::Outcome>()
        },
    );
    let request = sdk::request(
        KIND_31,
        &data(&document),
        &json!({"path": "/a/../b", "method": "get"}),
        None,
    );
    let (_, terminal) = sdk::drive(&provider, request, &["{}"]).await;
    assert_eq!(terminal.unwrap_err().code(), "ERR_REFUSED");
    assert_eq!(entered.get(), 0);
}

#[tokio::test]
async fn a_body_only_multipart_types_the_kinds_exclude_can_carry_is_an_exclusion() {
    // OA31-132 excludes requests with `multipart/*` content other than `multipart/form-data`
    // (applied by OA31-073), so a target whose request body declares only such types is
    // excluded. Its TRACE neighbor needs a header parameter and is unsendable under OA31-109.
    let body =
        json!({"required": true, "content": {"multipart/mixed": {}, "multipart/related": {}}});
    for version in ["3.1.2", "3.0.4"] {
        let document = json!({
            "openapi": version,
            "info": {"title": "Mixed", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {"/bundle": {
                "post": {"requestBody": body, "responses": {"204": {"description": "empty"}}},
                "trace": {"parameters":[{"name":"X-Note","in":"header","required":true,"schema":{"type":"string"}}],
                    "responses": {"204": {"description": "empty"}}}
            }}
        })
        .to_string();
        let kind = if version.starts_with("3.0") {
            openbindings_openapi::KIND_30
        } else {
            KIND_31
        };
        let result = sdk::pulled(&OpenApi::default(), kind, &data(&document)).await;
        let report = sdk::result_json(&result)["report"].clone();
        let omitted = report["omitted"].as_array().unwrap();
        let post = omitted
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1bundle/post")
            .unwrap();
        assert_eq!(post["status"], "excluded", "{version}");
        assert_eq!(
            post["reasonCode"], "openbindings.openapi.request-media-excluded",
            "{version}"
        );
        assert_eq!(post["rule"], "OA31-073", "{version}");
        let trace = omitted
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1bundle/trace")
            .unwrap();
        assert_eq!(trace["status"], "excluded", "{version}");
        assert_eq!(
            trace["reasonCode"], "openbindings.openapi.trace-unsendable",
            "{version}"
        );
        assert_eq!(trace["rule"], "OA31-109", "{version}");
        // A call refuses before any request, for the same reason.
        let request = sdk::request(
            kind,
            &data(&document),
            &json!({"path": "/bundle", "method": "post"}),
            None,
        );
        let value = openbindings::JsonValue::parse(r#"{"body":"AAE="}"#).unwrap();
        assert!(matches!(
            OpenApi::default().call_result(&request, Some(&value)).await,
            Ok(Call::Refused(ref refusal)) if refusal.code() == "request-media-excluded"
        ));
    }
}

#[tokio::test]
async fn only_a_required_body_of_excluded_multipart_types_excludes_its_target() {
    // OA31-055: an absent `body` contributes nothing, so a target whose optional request body
    // declares only `multipart/*` types other than `multipart/form-data` is a request the
    // kinds send without content: it is offered without its body, as an optional form
    // nothing can be sent under is. A key that is not a media type makes the body unusable
    // (OA31-035), which is no exclusion.
    for version in ["3.1.2", "3.0.4"] {
        let kind = if version.starts_with("3.0") {
            openbindings_openapi::KIND_30
        } else {
            KIND_31
        };
        let document = json!({
            "openapi": version,
            "info": {"title": "Mixed", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {
                "/optional": {"post": {
                    "operationId": "optional",
                    "requestBody": {"content": {"multipart/mixed": {}}},
                    "responses": {"204": {"description": "empty"}}
                }},
                "/unparsed": {"post": {
                    "operationId": "unparsed",
                    "requestBody": {"required": true, "content": {"multipart/mixed": {}, "not a media type": {}}},
                    "responses": {"204": {"description": "empty"}}
                }}
            }
        })
        .to_string();
        let result = sdk::pulled(&OpenApi::default(), kind, &data(&document)).await;
        let json = sdk::result_json(&result);
        let omitted = json["report"]["omitted"].as_array().unwrap();
        assert!(
            !omitted
                .iter()
                .any(|e| e["details"]["target"] == "/paths/~1optional/post"),
            "{version}: {omitted:?}"
        );
        let binding = &json["additions"]["bindings"]["optional.api"]["data"];
        assert_eq!(binding["input"], json!({}), "{version}");
        let unparsed = omitted
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1unparsed/post")
            .unwrap();
        assert_eq!(unparsed["status"], "excluded", "{version}");
        assert_eq!(
            unparsed["reasonCode"], "openbindings.openapi.request-media-excluded",
            "{version}"
        );
        assert_eq!(unparsed["rule"], "OA31-073", "{version}");
        // The optional target is called without content, and refuses a body.
        let request = || {
            sdk::request(
                kind,
                &data(&document),
                &json!({"path": "/optional", "method": "post"}),
                None,
            )
        };
        assert!(matches!(
            OpenApi::default().call_result(&request(), None).await,
            Ok(Call::Sent)
        ));
        let value = openbindings::JsonValue::parse(r#"{"body":"AAE="}"#).unwrap();
        assert!(matches!(
            OpenApi::default()
                .call_result(&request(), Some(&value))
                .await,
            Ok(Call::Refused(_))
        ));
    }
    // A malformed neighbor leaves the selected JSON representation intact.
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Unusable", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/items": {"post": {
            "requestBody": {"content": {"application/json": {}, "not a media type": {}}},
            "responses": {"204": {"description": "empty"}}
        }}}
    })
    .to_string();
    let request = sdk::request(
        KIND_31,
        &data(&document),
        &json!({"path": "/items", "method": "post"}),
        None,
    );
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    sdk::values(&provider, request, &[r#"{"body":{"a":1}}"#])
        .await
        .unwrap();
    let records = seen.borrow();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].header("content-type"), Some("application/json"));
    assert_eq!(records[0].body.as_deref(), Some(r#"{"a":1}"#));
}

#[tokio::test]
async fn a_body_whose_every_key_is_not_a_media_type_is_unusable() {
    // OA31-035: a key that is not a media type makes the request body unusable, which is a
    // kind rule, when no key is one as well. A required such body leaves the target nothing to
    // call, reported under that rule; an optional one is offered without its body, as an
    // optional body beside one good key is.
    for version in ["3.1.2", "3.0.4"] {
        let kind = if version.starts_with("3.0") {
            openbindings_openapi::KIND_30
        } else {
            KIND_31
        };
        let document = json!({
            "openapi": version,
            "info": {"title": "Unparsed", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": {
                "/required": {"post": {
                    "operationId": "required",
                    "requestBody": {"required": true, "content": {"not a media type": {}}},
                    "responses": {"204": {"description": "empty"}}
                }},
                "/optional": {"post": {
                    "operationId": "optional",
                    "requestBody": {"content": {"not a media type": {}, "neither": {}}},
                    "responses": {"204": {"description": "empty"}}
                }}
            }
        })
        .to_string();
        let result = sdk::pulled(&OpenApi::default(), kind, &data(&document)).await;
        let json = sdk::result_json(&result);
        let omitted = json["report"]["omitted"].as_array().unwrap();
        assert_eq!(omitted.len(), 1, "{version}: {omitted:?}");
        let required = &omitted[0];
        assert_eq!(required["details"]["target"], "/paths/~1required/post");
        assert_eq!(required["status"], "invalid", "{version}");
        assert_eq!(
            required["reasonCode"], "openbindings.openapi.request-media-unchosen",
            "{version}"
        );
        assert_eq!(required["details"]["class"], "unusable", "{version}");
        assert_eq!(
            required["message"],
            r#"The only request content key "not a media type" is malformed, so a binding's media must name the type (OA31-033)."#
        );
        let mut several: Value = serde_json_compat::from_str(&document).unwrap();
        several["paths"]["/required"]["post"]["requestBody"]["content"]["also malformed"] =
            json!({});
        let several = sdk::pulled(&OpenApi::default(), kind, &data(&several.to_string())).await;
        let several = sdk::result_json(&several);
        let omitted = &several["report"]["omitted"][0];
        assert_eq!(omitted["status"], "invalid");
        assert_eq!(
            omitted["reasonCode"],
            "openbindings.openapi.request-media-unusable"
        );
        assert_eq!(omitted["details"]["class"], "unusable");
        assert_eq!(
            omitted["details"]["remedy"]["target"],
            "/paths/~1required/post/requestBody/content"
        );
        let request = sdk::request(
            kind,
            &data(&document),
            &json!({"method":"post","path":"/required","media":"application/json"}),
            None,
        );
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        sdk::values(&provider, request, &[r#"{"body":{"field":"chosen"}}"#])
            .await
            .unwrap();
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(
            seen.borrow()[0].body.as_deref(),
            Some(r#"{"field":"chosen"}"#)
        );
        assert_eq!(
            seen.borrow()[0].header("content-type"),
            Some("application/json")
        );
        let binding = &json["additions"]["bindings"]["optional.api"]["data"];
        assert_eq!(binding["input"], json!({}), "{version}");
        let lossy = sdk::added(&result)
            .iter()
            .flat_map(|a| a["lossy"].as_array().cloned().unwrap_or_default())
            .any(|l| l["reasonCode"] == "openbindings.openapi.request-body-not-sendable");
        assert!(lossy, "{version}");
        // A call sends no body under either, and the optional target is called without one.
        let value = JsonValue::parse(r#"{"body":"AAE="}"#).unwrap();
        for (path, without) in [
            ("/required", Some("request-media-unchosen")),
            ("/optional", None),
        ] {
            let request = sdk::request(
                kind,
                &data(&document),
                &json!({"path": path, "method": "post"}),
                None,
            );
            let provider = OpenApi::default();
            assert!(matches!(
                provider.call_result(&request, Some(&value)).await,
                Ok(Call::Refused(ref refusal)) if refusal.code() == "request-media-unchosen"
            ));
            let decided = provider.call_result(&request, None).await;
            match without {
                Some(reason) => assert!(
                    matches!(decided, Ok(Call::Refused(ref r)) if r.code() == reason),
                    "{version} {path}: {decided:?}"
                ),
                None => assert!(
                    matches!(decided, Ok(Call::Sent)),
                    "{version} {path}: {decided:?}"
                ),
            }
        }
    }
}

#[tokio::test]
async fn a_parameter_list_holding_one_parameter_twice_is_unusable_and_named() {
    // OA31-029: a parameter is identified by `name` and `in`, and a list holding one
    // parameter twice is unusable, so the target depending on it is unusable (OA31-023): a
    // kind rule, not this implementation's limit. Header names compare ignoring ASCII case
    // (OA31-030). The report names the list and the parameter, and a call refuses for the
    // same reason. Each list is judged on its own: an Operation parameter overriding a Path
    // Item one is no repetition.
    let slug =
        json!({"name": "slug", "in": "path", "required": true, "schema": {"type": "string"}});
    let header = |name: &str| json!({"name": name, "in": "header", "schema": {"type": "string"}});
    let empty = json!({"204": {"description": "empty"}});
    for version in ["3.1.2", "3.0.4"] {
        let kind = if version.starts_with("3.0") {
            openbindings_openapi::KIND_30
        } else {
            KIND_31
        };
        let document = json!({
            "openapi": version,
            "info": {"title": "Repeated", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "components": {"parameters": {"Slug": slug}},
            "paths": {
                "/items/{slug}/{slug}": {
                    "patch": {"parameters": [slug, {"$ref": "#/components/parameters/Slug"}], "responses": empty},
                    "delete": {"parameters": [slug, slug], "responses": empty}
                },
                "/notes": {
                    "parameters": [header("X-Note"), header("x-note")],
                    "get": {"responses": empty}
                },
                "/kept/{slug}": {
                    "parameters": [slug],
                    "get": {"parameters": [slug], "responses": empty}
                }
            }
        })
        .to_string();
        let result = sdk::pulled(&OpenApi::default(), kind, &data(&document)).await;
        let json = sdk::result_json(&result);
        let mut omitted = json["report"]["omitted"].as_array().unwrap().clone();
        omitted.sort_by_key(|e| e["details"]["target"].as_str().unwrap().to_owned());
        let targets: Vec<_> = omitted
            .iter()
            .map(|e| e["details"]["target"].as_str().unwrap())
            .collect();
        assert_eq!(
            targets,
            [
                "/paths/~1items~1{slug}~1{slug}/delete",
                "/paths/~1items~1{slug}~1{slug}/patch",
                "/paths/~1notes/get"
            ],
            "{version}"
        );
        for (entry, named) in omitted.iter().zip([
            r#"The Operation Object's parameters list declares the path parameter "slug" twice"#,
            r#"The Operation Object's parameters list declares the path parameter "slug" twice"#,
            r#"The Path Item's parameters list declares the header parameter "X-Note" twice"#,
        ]) {
            assert_eq!(entry["status"], "excluded", "{version}");
            assert_eq!(
                entry["reasonCode"], "openbindings.openapi.parameter-list-unusable",
                "{version}"
            );
            assert_eq!(entry["rule"], "OA31-029", "{version}");
            let message = entry["message"].as_str().unwrap();
            assert!(message.contains("(OA31-029)"), "{version}: {message}");
            assert!(message.contains(named), "{version}: {message}");
            assert!(
                !message.contains("not declared invalid"),
                "{version}: {message}"
            );
        }
        assert!(sdk::binding_for(&result, "/kept/{slug}", "get").is_some());
        // A call of such a target refuses before any request, for the same reason.
        let request = sdk::request(
            kind,
            &data(&document),
            &json!({"path": "/items/{slug}/{slug}", "method": "delete"}),
            None,
        );
        let value = JsonValue::parse(r#"{"path":{"slug":"a"}}"#).unwrap();
        let decided = OpenApi::default().call_result(&request, Some(&value)).await;
        assert!(
            matches!(
                decided,
                Ok(Call::Refused(ref refusal)) if refusal.code() == "parameter-list-unusable"
            ),
            "{version}: {decided:?}"
        );
    }
}

#[tokio::test]
async fn what_an_unresolved_reference_needs_is_named_by_its_absolute_uri() {
    // The adapter fetches nothing, so a reference to a resource the host did not supply
    // (OA31-016) does not resolve here. A target whose declarations depend on one is still
    // omitted as before, and a schema that needs one is still left out, but each warning
    // names every such resource by its absolute URI, resolved against the base of the
    // document holding the reference (OA31-019), with its fragment and source pointer.
    // An unresolved relative reference in an embedded document is named as written.
    let empty = json!({"204": {"description": "empty"}});
    let operations = json!({
        "/search": {"get": {
            "operationId": "search",
            "parameters": [
                {"$ref": "./shared.json#/components/parameters/Min"},
                {"$ref": "../common/limits.json#/components/parameters/Max"}
            ],
            "responses": empty
        }},
        "/upload": {"post": {
            "operationId": "upload",
            "requestBody": {"required": true, "content": {"multipart/form-data": {
                "schema": {"$ref": "./components/upload.json#/components/schemas/Upload"}
            }}},
            "responses": empty
        }},
        "/attachments": {"post": {
            "operationId": "attach",
            "requestBody": {"required": true, "content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {"file": {"$ref": "./file.json"}}}
            }}},
            "responses": empty
        }},
        "/drafts": {"post": {
            "operationId": "draft",
            "requestBody": {"content": {"multipart/form-data": {
                "schema": {"type": "object", "properties": {"text": {"$ref": "./note.json"}}}
            }}},
            "responses": empty
        }},
        "/factions": {"get": {
            "operationId": "factions",
            "responses": {"200": {"description": "ok", "content": {"application/json": {
                "schema": {"type": "object", "properties": {
                    "data": {"$ref": "../models/Faction.json"},
                    "meta": {"$ref": "https://models.example.test/Meta.json#/x"}
                }}
            }}}}
        }}
    });
    let message = |entries: &[Value], pointer: &str| -> String {
        entries
            .iter()
            .find(|e| e["details"]["target"] == pointer)
            .unwrap_or_else(|| panic!("{pointer}: {entries:?}"))["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let loss = |result: &openbindings_source_pull::PullResult, binding: &str, code: &str| {
        sdk::added(result)
            .iter()
            .find(|a| a["binding"] == binding)
            .and_then(|a| a["lossy"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .find(|l| l["reasonCode"] == format!("openbindings.openapi.{code}"))
            .unwrap_or_else(|| panic!("{binding} {code}: {:?}", sdk::added(result)))
    };
    for version in ["3.1.2", "3.0.4"] {
        let kind = if version.starts_with("3.0") {
            openbindings_openapi::KIND_30
        } else {
            KIND_31
        };
        let document = json!({
            "openapi": version,
            "info": {"title": "Split", "version": "1"},
            "servers": [{"url": "https://api.example.test"}],
            "paths": operations
        });
        // At a location, each resource is named by the URI its reference resolves to.
        let at = sdk::source_data(
            &document,
            Some("https://specs.example.test/api/v1/root.json"),
        );
        let result = sdk::pulled(&OpenApi::default(), kind, &at).await;
        let json = sdk::result_json(&result);
        let omitted = json["report"]["omitted"].as_array().unwrap().clone();
        assert_eq!(omitted.len(), 3, "{version}: {omitted:?}");
        for entry in &omitted {
            assert_eq!(entry["status"], "implementation-unsupported", "{version}");
            let reason = if entry["details"]["target"] == "/paths/~1attachments/post" {
                "form-body-unimplemented"
            } else {
                "operation-description-unavailable"
            };
            assert_eq!(
                entry["reasonCode"],
                format!("openbindings.openapi.{reason}"),
                "{version}"
            );
        }
        let files = |entry: &Value| entry["details"]["inventory"]["requiredResources"].clone();
        let search_entry = omitted
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1search/get")
            .unwrap();
        assert_eq!(
            files(search_entry),
            json!([
                "https://specs.example.test/api/common/limits.json",
                "https://specs.example.test/api/v1/shared.json"
            ])
        );
        let draft = loss(&result, "draft.api", "request-body-not-sendable");
        assert_eq!(
            files(&draft),
            json!(["https://specs.example.test/api/v1/note.json"])
        );
        let search = message(&omitted, "/paths/~1search/get");
        let once = |message: &str, reference: &str, pointer: &str| {
            assert_eq!(
                message
                    .lines()
                    .next()
                    .unwrap()
                    .split(" Supply the resource at ")
                    .next()
                    .unwrap()
                    .matches(reference)
                    .count(),
                1,
                "{version}: {message}"
            );
            assert_eq!(message.matches(pointer).count(), 1, "{version}: {message}");
        };
        once(
            &search,
            "https://specs.example.test/api/common/limits.json#/components/parameters/Max",
            "/paths/~1search/get/parameters/1/$ref",
        );
        once(
            &search,
            "https://specs.example.test/api/v1/shared.json#/components/parameters/Min",
            "/paths/~1search/get/parameters/0/$ref",
        );
        let upload = message(&omitted, "/paths/~1upload/post");
        once(
            &upload,
            "https://specs.example.test/api/v1/components/upload.json#/components/schemas/Upload",
            "/paths/~1upload/post/requestBody/content/multipart~1form-data/schema/$ref",
        );
        let attach = message(&omitted, "/paths/~1attachments/post");
        once(
            &attach,
            "https://specs.example.test/api/v1/file.json",
            "/paths/~1attachments/post/requestBody/content/multipart~1form-data/schema/properties/file/$ref",
        );
        once(
            draft["message"].as_str().unwrap(),
            "https://specs.example.test/api/v1/note.json",
            "/paths/~1drafts/post/requestBody/content/multipart~1form-data/schema/properties/text/$ref",
        );
        let faction_loss = loss(&result, "factions.api", "referenced-resource-missing");
        let factions = faction_loss["message"].as_str().unwrap();
        assert!(!factions.contains("Bundle the description"));
        once(
            factions,
            "https://models.example.test/Meta.json#/x",
            "/paths/~1factions/get/responses/200/content/application~1json/schema/properties/meta/$ref",
        );
        once(
            factions,
            "https://specs.example.test/api/models/Faction.json",
            "/paths/~1factions/get/responses/200/content/application~1json/schema/properties/data/$ref",
        );
        // Without a location, these relative OpenAPI references have no base.
        let embedded = sdk::source_data(&document, None);
        let result = sdk::pulled(&OpenApi::default(), kind, &embedded).await;
        let json = sdk::result_json(&result);
        let omitted = json["report"]["omitted"].as_array().unwrap().clone();
        let search_entry = omitted
            .iter()
            .find(|e| e["details"]["target"] == "/paths/~1search/get")
            .unwrap();
        assert_eq!(
            files(search_entry),
            json!(["../common/limits.json", "./shared.json"])
        );
        let search = message(&omitted, "/paths/~1search/get");
        assert!(search.contains(
            r#"The relative reference "./shared.json#/components/parameters/Min" at "/paths/~1search/get/parameters/0/$ref" has no base (OA31-020)."#
        ), "{search}");
        once(
            &search,
            "../common/limits.json#/components/parameters/Max",
            "/paths/~1search/get/parameters/1/$ref",
        );
        once(
            &search,
            "./shared.json#/components/parameters/Min",
            "/paths/~1search/get/parameters/0/$ref",
        );
        let faction_loss = loss(&result, "factions.api", "referenced-resource-missing");
        let factions = faction_loss["message"].as_str().unwrap();
        assert!(!factions.contains("Bundle the description"));
        once(
            factions,
            "https://models.example.test/Meta.json#/x",
            "/paths/~1factions/get/responses/200/content/application~1json/schema/properties/meta/$ref",
        );
        once(
            factions,
            "../models/Faction.json",
            "/paths/~1factions/get/responses/200/content/application~1json/schema/properties/data/$ref",
        );
        if kind == KIND_31 {
            assert!(factions.contains(
                r#"The reference "../models/Faction.json" at "/paths/~1factions/get/responses/200/content/application~1json/schema/properties/data/$ref" could not be resolved."#
            ), "{factions}");
            assert_eq!(
                files(&faction_loss),
                json!([
                    "../models/Faction.json",
                    "https://models.example.test/Meta.json"
                ])
            );
        }
        // A resource the host supplies resolves, and nothing is named.
        let library = |name: &str| {
            json!({
                "openapi": version,
                "info": {"title": "Library", "version": "1"},
                "paths": {},
                "components": {"parameters": {name: {
                    "name": name.to_lowercase(), "in": "query", "schema": {"type": "integer"}
                }}}
            })
            .to_string()
            .into_bytes()
        };
        let mut options = Options::default();
        options.resources = vec![
            ResourceInput::at(
                "https://specs.example.test/api/v1/shared.json",
                library("Min"),
            )
            .unwrap(),
            ResourceInput::at(
                "https://specs.example.test/api/common/limits.json",
                library("Max"),
            )
            .unwrap(),
        ];
        let result = sdk::pulled(&OpenApi::new(options).unwrap(), kind, &at).await;
        assert!(
            sdk::binding_for(&result, "/search", "get").is_some(),
            "{version}: {:?}",
            sdk::omissions(&result)
        );
    }
}

#[tokio::test]
async fn pull_projects_a_schema_with_a_relative_id_with_and_without_a_location() {
    let document = json!({
        "openapi": "3.1.0",
        "info": {"title": "Pets", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {"/pet": {"get": {
            "operationId": "getPet",
            "responses": {"200": {"description": "ok", "content": {"application/json": {
                "schema": {"$ref": "#/components/schemas/Pet"}
            }}}}
        }}},
        "components": {"schemas": {
            "Pet": {"type": "object", "properties": {
                "category": {"$ref": "#/components/schemas/Category"},
                "byId": {"$ref": "/schemas/category"}
            }},
            "Category": {"$id": "/schemas/category", "type": "object"}
        }}
    });
    for location in [None, Some(LOCATION)] {
        let source = sdk::source_data(&document, location);
        let result = sdk::pulled(&OpenApi::default(), KIND_31, &source).await;
        let additions = &sdk::result_json(&result)["additions"];
        assert_eq!(
            additions["operations"]["getPet"]["output"],
            json!({"$ref": "#/schemas/Pet"})
        );
        assert_eq!(
            additions["schemas"]["Pet"]["properties"],
            json!({
                "category": {"$ref": "#/schemas/Category"}, "byId": {"$ref": "#/schemas/Category"}
            })
        );
        assert_eq!(additions["schemas"]["Category"], json!({"type": "object"}));
        let getpet = sdk::added(&result)
            .into_iter()
            .find(|a| a["binding"] == "getPet.api")
            .unwrap();
        assert!(getpet.get("lossy").is_none(), "{getpet}");
    }
}

#[tokio::test]
async fn a_target_a_kind_rule_makes_unusable_is_excluded_under_the_rule_that_applies() {
    // The source-puller interface keeps `implementation-unsupported` for what the kind
    // admits and this implementation did not represent; a target a kind rule makes
    // unusable is left out by that rule. A reason several rules decide names the one that
    // applies to the target, and the parameter that makes it unusable.
    let get = |parameter: Value| json!({"get": {"parameters": [parameter], "responses": {"204": {"description": "empty"}}}});
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Ruled", "version": "1"},
        "servers": [{"url": "https://api.example.test"}],
        "paths": {
            "/owned": get(json!({"name": "Content-Encoding", "in": "header", "required": true, "schema": {"type": "integer"}})),
            "/host": get(json!({"name": "Host", "in": "header", "required": true, "schema": {"type": "string"}})),
            "/spaced": get(json!({"name": "X Note", "in": "header", "required": true, "schema": {"type": "string"}})),
            "/form": get(json!({"name": "f", "in": "query", "required": true,
                "content": {"application/x-www-form-urlencoded": {}}})),
            "/latin": get(json!({"name": "l", "in": "query", "required": true,
                "content": {"text/plain; charset=iso-8859-1": {}}})),
            "/ok": get(json!({"name": "q", "in": "query", "schema": {"type": "string"}}))
        }
    })
    .to_string();
    let result = pulled(&OpenApi::default(), &document).await;
    let json = sdk::result_json(&result.result);
    let omitted = json["report"]["omitted"].as_array().unwrap();
    for (path, reason, rule, named) in [
        (
            "owned",
            "header-parameter-unusable",
            "OA31-104",
            r#"header parameter "Content-Encoding""#,
        ),
        (
            "host",
            "header-parameter-unusable",
            "OA31-108",
            r#"header parameter "Host""#,
        ),
        (
            "spaced",
            "header-parameter-unusable",
            "OA31-071",
            r#"header parameter "X Note""#,
        ),
        (
            "form",
            "content-parameter-unusable",
            "OA31-063",
            r#"query parameter "f" cannot be sent because its content media type is a form"#,
        ),
        (
            "latin",
            "content-parameter-unusable",
            "OA31-074",
            r#"query parameter "l" cannot be sent because its content media type is text in a charset other than UTF-8 or US-ASCII"#,
        ),
    ] {
        let entry = omitted
            .iter()
            .find(|e| e["details"]["target"] == format!("/paths/~1{path}/get"))
            .unwrap_or_else(|| panic!("{path}: {omitted:?}"));
        assert_eq!(entry["status"], "excluded", "{path}");
        assert_eq!(
            entry["reasonCode"],
            format!("openbindings.openapi.{reason}"),
            "{path}"
        );
        assert_eq!(entry["rule"], rule, "{path}");
        let message = entry["message"].as_str().unwrap();
        assert!(message.contains(named), "{path}: {message}");
        assert!(message.contains(&format!("({rule}).")), "{path}: {message}");
        // The target has no other binding: a call an author binds is refused the same way.
        for input in [
            "{}",
            r#"{"header":{"Content-Length":1,"Host":"h","X Note":"n"},"query":{"f":{},"l":"l"}}"#,
        ] {
            let refused = OpenApi::default()
                .call_result(
                    &sdk::request(
                        KIND_31,
                        &data(&document),
                        &json!({"path": format!("/{path}"), "method": "get"}),
                        None,
                    ),
                    Some(&openbindings::JsonValue::parse(input).unwrap()),
                )
                .await;
            assert!(matches!(refused, Ok(Call::Refused(_))), "{path} {input}");
        }
    }
    assert!(sdk::binding_for(&result.result, "/ok", "get").is_some());
    // Excluded targets do not keep the pull from being complete.
    assert!(result.complete());
}

#[tokio::test]
async fn bundling_a_missing_request_schema_restores_input_checking() {
    let mut api = json!({"openapi":"3.1.0","info":{"title":"Lots","version":"1"},
        "servers":[{"url":"https://lots.example"}],
        "paths":{"/lots":{"post":{"operationId":"addLot","requestBody":{"required":true,"content":{
            "application/json":{"schema":{"$ref":"parts.json#/Lot"}}}},"responses":{"204":{"description":"ok"}}}}}});
    let adapter = OpenApi::default();
    let split = pulled(&adapter, &api.to_string()).await;
    let result = sdk::result_json(&split.result);
    let input = &result["additions"]["operations"]["addLot"]["input"];
    let accepts_text = |input: &Value| {
        sdk::satisfies(
            &JsonValue::parse(input.to_string()).unwrap(),
            r#"{"payload":"text"}"#,
        )
    };
    assert!(accepts_text(input));
    let warning = &sdk::added(&split.result)[0]["lossy"][0]["message"];
    let warning = warning.as_str().unwrap();
    assert!(
        warning.contains("https://descriptions.example.invalid/parts.json#/Lot"),
        "{warning}"
    );
    assert!(
        warning
            .ends_with("Supply the resource at https://descriptions.example.invalid/parts.json."),
        "{warning}"
    );

    // The bundle inlines the schema the external pointer identifies.
    api["paths"]["/lots"]["post"]["requestBody"]["content"]["application/json"]["schema"] =
        json!({"type":"integer"});
    let bundled = pulled(&adapter, &api.to_string()).await;
    assert!(bundled.lossless());
    let result = sdk::result_json(&bundled.result);
    assert!(!accepts_text(
        &result["additions"]["operations"]["addLot"]["input"]
    ));
}

#[tokio::test]
async fn split_description_names_both_missing_files_in_structured_report_details() {
    // Round 4: one missing file hides a path, the other hides an offered response schema.
    let doc = json!({"openapi":"3.1.0","info":{"title":"Split","version":"1"},
        "servers":[{"url":"http://127.0.0.1:19802"}],
        "paths":{"/health":{"$ref":"paths.json#/health"},
            "/docs":{"get":{"operationId":"listDocuments","responses":{"200":{"description":"ok",
                "content":{"application/json":{"schema":{"$ref":"schemas/common.json#/Doc"}}}}}}}}});
    let result = pulled(&OpenApi::default(), &doc.to_string()).await;
    let report = &sdk::result_json(&result.result)["report"];
    let files = |entry: &Value| entry["details"]["inventory"]["requiredResources"].clone();
    assert_eq!(
        files(&report["limitation"]),
        json!([
            "https://descriptions.example.invalid/paths.json",
            "https://descriptions.example.invalid/schemas/common.json"
        ])
    );
    let omission = &report["omitted"][0];
    assert_eq!(
        omission["reasonCode"],
        "openbindings.openapi.path-item-resource-missing"
    );
    assert_eq!(omission["details"]["declaration"], "/paths/~1health/$ref");
    assert_eq!(omission["details"]["path"], "/health");
    assert_eq!(
        files(omission),
        json!(["https://descriptions.example.invalid/paths.json"])
    );
    let mut mounts = doc.clone();
    mounts["paths"] = json!({"/a/b":{"$ref":"paths.json#/a"},"/b":{"$ref":"paths.json#/b"}});
    let embedded = sdk::pulled(
        &OpenApi::default(),
        KIND_31,
        &sdk::source_data(&mounts, None),
    )
    .await;
    let embedded = &sdk::result_json(&embedded)["report"];
    assert_eq!(files(&embedded["limitation"]), json!(["paths.json"]));
    assert_eq!(embedded["omitted"].as_array().unwrap().len(), 2);
    for omission in embedded["omitted"].as_array().unwrap() {
        assert_eq!(files(omission), json!(["paths.json"]));
        assert!(
            omission["message"]
                .as_str()
                .unwrap()
                .contains(omission["details"]["declaration"].as_str().unwrap())
        );
    }
    let added = &report["added"][0];
    assert_eq!(added["binding"], "listDocuments.api");
    let loss = &added["lossy"][0];
    assert_eq!(
        loss["reasonCode"],
        "openbindings.openapi.referenced-resource-missing"
    );
    assert_eq!(
        files(loss),
        json!(["https://descriptions.example.invalid/schemas/common.json"])
    );
}

#[tokio::test]
async fn an_existing_binding_reports_the_external_schema_after_replacement() {
    let mut api = json!({"openapi":"3.1.0","info":{"title":"Lots","version":"1"},"paths":{"/lots":{"get":{"operationId":"lots","responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object"}}}}}}}}});
    let held = pulled(&OpenApi::default(), &api.to_string()).await;
    api["paths"]["/lots"]["get"]["responses"]["200"]["content"]["application/json"]["schema"] =
        json!({"$ref":"lots.json#/Lot"});
    let mut obi: Value = serde_json_compat::from_str(&held.text()).unwrap();
    obi["sources"][sdk::SOURCE]["data"]["document"] = api;
    let checked = sdk::pull_document(
        &OpenApi::default(),
        sdk::conformant(&obi.to_string()),
        sdk::SOURCE,
    )
    .await
    .ok()
    .unwrap();
    let report = &sdk::result_json(&checked.result)["report"];
    assert_eq!(report["exhaustive"], false);
    let files = json!(["https://descriptions.example.invalid/lots.json"]);
    assert_eq!(
        report["limitation"]["details"]["inventory"]["requiredResources"],
        files
    );
    assert_eq!(
        report["existing"][0]["notices"][0]["details"]["inventory"]["requiredResources"],
        files
    );
}
