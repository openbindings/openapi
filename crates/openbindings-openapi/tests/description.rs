//! Kind description and source checking: what each role discloses, data schemas that
//! agree with what the kinds admit, and checked sources returned as they were proposed.
#[path = "support/sdk.rs"]
mod sdk;
use openbindings::JsonValue;
use openbindings_invocation::CancellationToken;
use openbindings_kind_description::{
    CheckResult, CheckSourceRequest, DescribeKindRequest, KindDescription, KindDescriptorExt,
    SourceCheckerExt,
};
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, OpenApi};
use sdk::satisfies;
use serde_json_compat::json;

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const LOCATION: &str = "https://descriptions.example.invalid/api.json";

async fn describe(provider: &OpenApi, kind: &str) -> KindDescription {
    provider
        .describe_kind(
            DescribeKindRequest::new(kind).unwrap(),
            CancellationToken::new(),
        )
        .await
        .ok()
        .unwrap()
}
fn document(version: &str) -> String {
    json!({
        "openapi": version,
        "info": {"title": "Described", "version": "1"},
        "servers": [{"url": "https://described.example.test"}],
        "paths": {"/ping": {"get": {"responses": {"204": {"description": "empty"}}}}}
    })
    .to_string()
}

#[tokio::test]
async fn descriptions_disclose_each_role_and_nothing_executes() {
    let provider = OpenApi::default();
    for (kind, version) in KINDS {
        let description = describe(&provider, kind).await;
        assert_eq!(description.kind().as_str().as_deref(), Some(kind));
        let text = description.description().as_str().unwrap().into_owned();
        assert!(text.contains(&version[..3]), "{text}");
        assert!(text.contains("not a published standard"), "{text}");
        let check = description.check().unwrap();
        let pull = description.pull().unwrap();
        assert!(!check.executes());
        assert!(!pull.executes());
        assert!(
            check
                .description()
                .as_str()
                .unwrap()
                .contains("fetches nothing")
        );
        assert!(description.invoke().is_none());
        assert!(description.source_data().is_some());
        assert!(description.binding_data().is_some());
    }
    // The call disclosure names a caller's base URL only where the provider accepts one, and
    // says, either way, that a server variable without `enum` lets the caller choose the
    // host (OA31-089).
    let mut strict = openbindings_openapi::Options::default();
    strict.caller_base_url = false;
    for (provider, base_url) in [
        (OpenApi::default(), true),
        (OpenApi::new(strict).unwrap(), false),
    ] {
        let invoker = provider.with_transport(
            |_: dynamic_openapi_client::transport::PreparedRequest, _| async {
                unreachable!("describing performs nothing") as dynamic_openapi_client::Outcome
            },
        );
        let invoke = invoker
            .describe_kind(
                DescribeKindRequest::new(KIND_31).unwrap(),
                CancellationToken::new(),
            )
            .await
            .ok()
            .unwrap()
            .invoke()
            .unwrap();
        assert!(!invoke.executes());
        let text = invoke.description().as_str().unwrap().into_owned();
        assert_eq!(text.contains("base URL"), base_url, "{text}");
        assert_eq!(text.contains("server.baseUrl"), base_url, "{text}");
        assert!(
            text.contains("A server variable the document declares without enum takes the value the caller's context supplies at server.variables"),
            "{text}"
        );
        // The overview names the context members a call reads and what each does, so a
        // caller whose sole declared server is wrong or a placeholder finds where to say so.
        let overview = invoker
            .describe_kind(
                DescribeKindRequest::new(KIND_31).unwrap(),
                CancellationToken::new(),
            )
            .await
            .ok()
            .unwrap()
            .description()
            .as_str()
            .unwrap()
            .into_owned();
        for member in ["server.url", "server.variables", "security", "credentials"] {
            assert!(overview.contains(member), "{member}: {overview}");
        }
        assert_eq!(
            overview.contains(
                "server.baseUrl, an absolute http or https URL with no userinfo, query or fragment, replaces the declared servers, so a call reaches the service when a sole declared server is wrong or a placeholder."
            ),
            base_url,
            "{overview}"
        );
    }
}

#[tokio::test]
async fn the_source_data_schema_agrees_with_what_the_kinds_admit() {
    let provider = OpenApi::default();
    for (kind, version) in KINDS {
        let schema = describe(&provider, kind).await.source_data().unwrap();
        let text = document(version);
        let object = &text;
        let other = if version.starts_with("3.1") {
            "3.0.4"
        } else {
            "3.1.2"
        };
        // Forms of the kind: each satisfies the schema, whether this implementation
        // accepts it or refuses it as unimplemented.
        for (data, accepted) in [
            (json!({"document": text}).to_string(), true),
            (format!(r#"{{"document":{object}}}"#), true),
            (
                format!(r#"{{"document":{object},"location":"{LOCATION}"}}"#),
                true,
            ),
            (json!({"location": LOCATION}).to_string(), false),
            (
                json!({"document": format!("openapi: {version}\ninfo: {{title: Y, version: '1'}}\npaths: {{}}\n")})
                    .to_string(),
                true,
            ),
        ] {
            assert!(satisfies(&schema, &data), "{kind} {data}");
            if accepted {
                let request =
                    CheckSourceRequest::new(kind, Some(JsonValue::parse(&data).unwrap()), None)
                        .unwrap();
                assert!(
                    provider
                        .check_source(request, CancellationToken::new())
                        .await
                        .is_ok_and(|answer| answer.into_checked().is_some()),
                    "{kind} {data}"
                );
            } else {
                let code = sdk::rejection(&provider, kind, &data).await;
                assert!(code.ends_with("-unimplemented"), "{code}");
            }
        }
        // Data is closed: a member the kinds do not define makes it not valid, and both the
        // schema and the check refuse it. A member beginning `x-` carries no meaning.
        let undefined = json!({"document": text, "surprise": true}).to_string();
        assert!(!satisfies(&schema, &undefined), "{kind}");
        assert_eq!(
            sdk::rejected(&provider, kind, &undefined).await,
            (
                "openbindings.openapi.undefined-member".to_owned(),
                r#"Source data member "/surprise" is undefined (OA31-010). Remove it."#.to_owned()
            )
        );
        let extended = json!({"document": text, "x-origin": {"tool": "fixture"}}).to_string();
        assert!(satisfies(&schema, &extended), "{kind}");
        let request =
            CheckSourceRequest::new(kind, Some(JsonValue::parse(&extended).unwrap()), None)
                .unwrap();
        let checked = provider
            .check_source(request, CancellationToken::new())
            .await
            .unwrap()
            .into_checked()
            .unwrap();
        assert_eq!(checked.data().unwrap().text(), extended);
        // A sample of data the schema refuses, each refused by the check as well. An object
        // with neither `document` nor `location` is one, however else it is extended.
        for data in [
            "null".to_owned(),
            "{}".to_owned(),
            r#"{"extra":true}"#.to_owned(),
            r#"{"x-only":true}"#.to_owned(),
            r#"{"document":7}"#.to_owned(),
            json!({"document": text, "location": "relative/api.json"}).to_string(),
            json!({"document": text, "location": format!("{LOCATION}#top")}).to_string(),
            r#"{"document":{"info":{}}}"#.to_owned(),
            format!(r#"{{"document":{}}}"#, document(other)),
        ] {
            assert!(!satisfies(&schema, &data), "{kind} {data}");
            sdk::rejection(&provider, kind, &data).await;
        }
    }
}

#[tokio::test]
async fn the_binding_data_schema_agrees_with_what_invocation_admits() {
    let provider = OpenApi::default();
    let schema = describe(&provider, KIND_31).await.binding_data().unwrap();
    let target = json!({"path": "/ping", "method": "get"});
    assert!(satisfies(&schema, &target.to_string()));
    for (member, example) in [
        (
            "input",
            r#"{"path": {"id": "id"}, "query": {"view": {"const": "brief"}}}"#,
        ),
        ("output", r#"{"body": "item", "header": {"ETag": "etag"}}"#),
    ] {
        let description = schema
            .get("properties")
            .unwrap()
            .get(member)
            .unwrap()
            .get("description")
            .unwrap();
        assert!(description.as_str().unwrap().contains(example));
        let mut binding = json!({"path":"/items/{id}","method":"get"});
        binding[member] = serde_json_compat::from_str(example).unwrap();
        assert!(satisfies(&schema, &binding.to_string()));
    }
    let refuser = || {
        OpenApi::default().with_transport(
            |_: dynamic_openapi_client::transport::PreparedRequest, _| async {
                unreachable!("refused before any request") as dynamic_openapi_client::Outcome
            },
        )
    };
    // Data of the kind, each satisfying the schema.
    for data in [
        json!({"path": "/ping", "method": "get", "x-note": "ignored"}),
        json!({"path": "/ping", "method": "get", "media": "application/json"}),
        json!({"path": "/ping", "method": "get", "input": {"query": {"q": "term", "v": {"const": 2}}, "body": "*"}}),
        json!({"path": "/ping", "method": "get", "failure": ["404", "5XX"]}),
        json!({"path": "/ping", "method": "get", "input": "{'query': $}"}),
        json!({"path": "/ping", "method": "get", "output": "$"}),
        json!({"path": "/ping", "method": "get", "failure": "$status = 404 ? {}"}),
    ] {
        assert!(satisfies(&schema, &data.to_string()), "{data}");
    }
    // A schema cannot check an expression's syntax, which a call does before any request.
    for data in [
        json!({"path": "/ping", "method": "get", "input": "{'query': $"}),
        json!({"path": "/ping", "method": "get", "output": "$ +"}),
        json!({"path": "/ping", "method": "get", "failure": ""}),
    ] {
        assert!(satisfies(&schema, &data.to_string()), "{data}");
        let request = sdk::request(
            KIND_31,
            &json!({"document": document("3.1.2")}).to_string(),
            &data,
            None,
        );
        let error = sdk::values(&refuser(), request, &["{}"]).await.unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED", "{data}");
    }
    // Data that is not valid under the kind: the schema and invocation both refuse it.
    for data in [
        json!({"path": "/ping", "method": "get", "operationId": "ping"}),
        json!({"path": "/ping", "method": "get", "faliure": ["404"]}),
        json!(null),
        json!({"path": "/ping"}),
        json!({"path": "/ping", "method": "GET"}),
        json!({"path": "ping", "method": "get"}),
        json!({"path": "/ping", "method": "get", "input": 7}),
        json!({"path": "/ping", "method": "get", "input": {"query": {"q": 7}}}),
        json!({"path": "/ping", "method": "get", "input": {"form": {}}}),
        json!({"path": "/ping", "method": "get", "failure": ["default"]}),
        json!({"path": "/ping", "method": "get", "failure": ["4xx"]}),
        json!({"path": "/ping", "method": "get", "media": 1}),
    ] {
        assert!(!satisfies(&schema, &data.to_string()), "{data}");
        let request = sdk::request(
            KIND_31,
            &json!({"document": document("3.1.2")}).to_string(),
            &data,
            None,
        );
        let error = sdk::values(&refuser(), request, &["{}"]).await.unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED", "{data}");
    }
}

#[tokio::test]
async fn a_checked_source_is_the_proposed_entry_unchanged() {
    let provider = OpenApi::default();
    for (kind, version) in KINDS {
        let text = document(version);
        // Spacing and number spellings survive, and context is never copied back.
        let data = format!(r#"{{ "location" : "{LOCATION}", "document" : {text} }}"#);
        let context = openbindings_invocation::Context::try_from(
            JsonValue::parse(r#"{"credentials":{"Token":"fixture-token"}}"#).unwrap(),
        )
        .unwrap();
        let request =
            CheckSourceRequest::new(kind, Some(JsonValue::parse(&data).unwrap()), Some(context))
                .unwrap();
        let checked = provider
            .check_source(request, CancellationToken::new())
            .await
            .unwrap()
            .into_checked()
            .unwrap();
        assert_eq!(checked.data().unwrap().text(), data);
        assert!(checked.description().is_none());
        assert!(!checked.value().value().text().contains("fixture-token"));
        // Absent data is not a source of either kind.
        let absent = CheckSourceRequest::new(kind, None, None).unwrap();
        match provider
            .check_source(absent, CancellationToken::new())
            .await
        {
            Ok(CheckResult::Rejected(rejection)) => assert_eq!(
                rejection.code().as_str().as_deref(),
                Some("openbindings.openapi.missing-source-data")
            ),
            _ => panic!("absent data is accepted"),
        }
        // A cancelled check stands behind nothing.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let request =
            CheckSourceRequest::new(kind, Some(JsonValue::parse(&data).unwrap()), None).unwrap();
        assert!(provider.check_source(request, cancelled).await.is_err());
    }
}

#[tokio::test]
async fn documents_outside_a_kind_and_missing_location_bytes_have_distinct_rejections() {
    let provider = OpenApi::default();
    // Each rejection says what is wrong and what to do: another minor version takes the
    // other kind, and a form this implementation does not read is named as one the kind
    // admits.
    for (kind, version) in KINDS {
        let other = if version.starts_with("3.1") {
            "3.0.4"
        } else {
            "3.1.2"
        };
        // Another OpenAPI minor version, no OpenAPI document at all, or Swagger 2.0.
        let other_kind = if kind == KIND_31 { KIND_30 } else { KIND_31 };
        for (data, cause, action) in [
            (
                format!(r#"{{"document":{}}}"#, document(other)),
                format!("The entry document declares \"{other}\" at /openapi"),
                format!("Use the source kind {other_kind}."),
            ),
            (
                r#"{"document":"{}"}"#.to_owned(),
                "The entry document lacks /openapi".to_owned(),
                "Correct the description at the root value.".to_owned(),
            ),
            (
                r#"{"document":{"swagger":"2.0","info":{"title":"S","version":"1"},"paths":{}}}"#
                    .to_owned(),
                "The entry document declares a Swagger version at /swagger".to_owned(),
                "Use the source kind local.openapi-2.0.r3.".to_owned(),
            ),
        ] {
            assert_eq!(
                sdk::rejected(&provider, kind, &data).await,
                (
                    "openbindings.openapi.unqualified-description".to_owned(),
                    format!("{cause}, so the source kind {kind} cannot read it. {action}")
                ),
                "{kind} {data}"
            );
        }
        let data = json!({"location": LOCATION}).to_string();
        let (code, message) = sdk::rejected(&provider, kind, &data).await;
        assert_eq!(
            code,
            "openbindings.openapi.document-retrieval-unimplemented"
        );
        assert!(
            message.starts_with("No entry document was supplied") && message.contains(LOCATION),
            "{message}"
        );
        // Supplied at that location, or in the source itself, the document is read.
        let mut options = openbindings_openapi::Options::default();
        let entry = document(version);
        options
            .location_documents
            .insert(LOCATION.to_owned(), std::sync::Arc::from(entry.as_bytes()));
        for (provider, data) in [
            (OpenApi::new(options).unwrap(), data),
            (OpenApi::default(), format!(r#"{{"document":{entry}}}"#)),
        ] {
            let data = JsonValue::parse(&data).unwrap();
            let request = CheckSourceRequest::new(kind, Some(data), None).unwrap();
            let checked = provider
                .check_source(request, CancellationToken::new())
                .await;
            assert!(checked.unwrap().into_checked().is_some());
        }
    }
}

/// Swagger 2.0 names its version `swagger`, and the rejection points there.
#[tokio::test]
async fn a_swagger_rejection_names_the_swagger_member() {
    let provider = OpenApi::default();
    let wrong = "The entry document's /swagger is not the string \"2.0\"";
    for (document, cause) in [
        (json!({"swagger": "2.0.0", "paths": {}}), wrong),
        (json!({"swagger": 2.0, "paths": {}}), wrong),
        (json!("swagger: 2\npaths: {}\n"), wrong),
        (json!({"paths": {}}), "The entry document lacks /swagger"),
    ] {
        let data = json!({"document": document}).to_string();
        let (code, message) = sdk::rejected(&provider, KIND_20, &data).await;
        assert_eq!(code, "openbindings.openapi.unqualified-description");
        assert!(message.starts_with(cause), "{message}");
    }
}

#[tokio::test]
async fn a_32_rejection_names_the_32_kind_and_the_kind_to_use() {
    use openbindings_openapi::KIND_32;
    let provider = OpenApi::default();
    for (kind, data, cause, action) in [
        (
            KIND_32,
            format!(r#"{{"document":{}}}"#, document("3.1.2")),
            "The entry document declares \"3.1.2\" at /openapi",
            format!(" Use the source kind {KIND_31}."),
        ),
        (
            KIND_32,
            format!(r#"{{"document":{}}}"#, document("3.0.4")),
            "The entry document declares \"3.0.4\" at /openapi",
            format!(" Use the source kind {KIND_30}."),
        ),
        (
            KIND_32,
            r#"{"document":"{}"}"#.to_owned(),
            "The entry document lacks /openapi",
            " Correct the description at the root value.".to_owned(),
        ),
        // A 3.2 document under another kind is pointed at the one 3.2 label.
        (
            KIND_31,
            format!(r#"{{"document":{}}}"#, document("3.2.1")),
            "The entry document declares \"3.2.1\" at /openapi",
            format!(" Use the source kind {KIND_32}."),
        ),
    ] {
        let (code, message) = sdk::rejected(&provider, kind, &data).await;
        assert_eq!(code, "openbindings.openapi.unqualified-description");
        assert_eq!(
            message,
            format!("{cause}, so the source kind {kind} cannot read it.{action}"),
            "{kind} {data}"
        );
        assert!(!message.contains("local.openapi-3.2.r3"), "{message}");
    }
}

#[tokio::test]
async fn the_32_kind_describes_each_sequence_record_as_its_own_output() {
    use openbindings_openapi::KIND_32;
    let provider = OpenApi::default();
    let described = describe(&provider, KIND_32).await;
    assert_eq!(described.kind().as_str().as_deref(), Some(KIND_32));
    let text = described.description().as_str().unwrap().into_owned();
    for phrase in [
        "OpenAPI 3.2 descriptions, read under OpenAPI 3.2.1.",
        "A final 2xx response whose content is a JSON sequence the binding accepts",
        "application/json-seq or a +json-seq type, application/jsonl or application/x-ndjson",
        "each record as its own output value, as the record is received",
        "a binding's output applies to each record once",
        "An empty sequence delivers no output values.",
        "may deliver the values of the records before the failure, and the call then fails",
        "A complete application/json array remains one output value, unchanged.",
        "not a published standard",
    ] {
        assert!(text.contains(phrase), "{phrase}: {text}");
    }
    // One label: the overview neither names a retired label nor calls itself a preview.
    assert!(!text.contains("local.openapi-3.2.r3"), "{text}");
    assert!(!text.contains("preview"), "{text}");
    // The earlier editions keep each response one output value.
    for (kind, _) in KINDS {
        let base = describe(&provider, kind).await;
        let base = base.description().as_str().unwrap();
        assert!(!base.contains("each record"), "{kind}: {base}");
        assert!(!base.contains("JSON sequence"), "{kind}: {base}");
    }
    assert!(described.invoke().is_none());
    // Bound to a transport, the 3.2 kind claims invocation with the shared call disclosure.
    let invoker = OpenApi::default().with_transport(
        |_: dynamic_openapi_client::transport::PreparedRequest, _| async {
            unreachable!("describing performs nothing") as dynamic_openapi_client::Outcome
        },
    );
    let call = openbindings_invocation::INVOKE_BINDING;
    let mut disclosures = vec![];
    for kind in [KIND_32, KIND_31] {
        let description = invoker
            .describe_kind(
                DescribeKindRequest::new(kind).unwrap(),
                CancellationToken::new(),
            )
            .await
            .ok()
            .unwrap();
        assert_eq!(description.kind().as_str().as_deref(), Some(kind));
        assert!(description.supports().any(|s| s == call), "{kind}");
        let invoke = description.invoke().unwrap();
        disclosures.push(invoke.description().as_str().unwrap().into_owned());
    }
    assert_eq!(disclosures[0], disclosures[1]);
    // A 3.2 source checks under the 3.2 label, returned unchanged.
    let data = json!({"document": document("3.2.0")}).to_string();
    let request =
        CheckSourceRequest::new(KIND_32, Some(JsonValue::parse(&data).unwrap()), None).unwrap();
    let checked = provider
        .check_source(request, CancellationToken::new())
        .await
        .unwrap()
        .into_checked()
        .unwrap();
    assert_eq!(checked.data().unwrap().text(), data);
}

#[tokio::test]
async fn binding_data_schema_covers_the_selectors_and_members_of_each_edition() {
    use openbindings_openapi::KIND_32;
    for kind in [KIND_30, KIND_31, KIND_32] {
        let schema = describe(&OpenApi::default(), kind)
            .await
            .binding_data()
            .unwrap();
        let accepts = |binding: serde_json_compat::Value| satisfies(&schema, &binding.to_string());
        let mut all = json!({"path":"/p","method":"post","media":"multipart/form-data",
            "partMedia":{"part":"application/json"},"arrayFormat":{"query":{"q":"indices"},"body":{"p":"repeat"}},
            "responseMedia":"application/json", "failure":["404","5XX"],"x-note":true,
            "input":{"path":{"id":"i"},"query":{"q":"q"},"header":{"X-ID":{"const":2}},"cookie":{"c":"c"},"body":"*"},
            "output":{"body":"result","header":{"ETag":"version"}}});
        assert!(accepts(all.clone()), "{kind}");
        all["input"]["querystring"] = json!({"filters":"filters"});
        assert_eq!(accepts(all.clone()), kind == KIND_32, "{kind} input");
        all["input"] = json!("$");
        all["arrayFormat"]["querystring"] = json!({"nested":"brackets"});
        assert_eq!(accepts(all), kind == KIND_32, "{kind} arrayFormat");
        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
        ] {
            assert_eq!(
                accepts(json!({"path":"/p","method":method})),
                method != "query" || kind == KIND_32
            );
        }
        // The schema checks token syntax. Target lookup checks the declared operation.
        for token in [
            "COPY",
            "Manage",
            "get",
            "GET",
            "CONNECT",
            "!#$%&'*+.^_`|~0-9A-Za-z-",
        ] {
            assert_eq!(
                accepts(json!({"path":"/p","additionalMethod":token})),
                kind == KIND_32
            );
        }
        for invalid in [
            json!({"path":"/p"}),
            json!({"method":"get"}),
            json!({"additionalMethod":"COPY"}),
            json!({"path":"/p","method":"get","additionalMethod":"COPY"}),
            json!({"path":"/p","target":{"method":"get"}}),
            json!({"path":"/p","additionalMethod":null}),
            json!({"path":"/p","additionalMethod":""}),
            json!({"path":"/p","additionalMethod":"NO SPACE"}),
            json!({"path":"/p","additionalMethod":"A/B"}),
            json!({"path":"/p","additionalMethod":"GÉT"}),
        ] {
            assert!(!accepts(invalid.clone()), "{kind} {invalid}");
        }
    }
}
