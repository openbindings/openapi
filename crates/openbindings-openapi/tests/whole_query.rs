//! OA32-014: the operation input and the named form fields describe the same value.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_31, KIND_32, OpenApi, RefusalClass};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";

fn document() -> Value {
    document_with("text/plain")
}

/// A form whose required member `from` declares this `contentType`.
fn document_with(content_type: &str) -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title":"Reports","version":"1"},
        "servers": [{"url":"https://example.test"}],
        "paths": {"/sales":{"get":{
            "operationId":"sales",
            "parameters":[{"in":"querystring","name":"filter","required":true,
                "content":{(FORM):{"schema":{"$ref":"#/components/schemas/Filter"},
                    "encoding":{"from":{"contentType":content_type}}}}}],
            "responses":{"204":{"description":"Empty"}}
        }}},
        "components":{"schemas":{"Filter":{
            "type":"object","required":["from"],"additionalProperties":false,
            "properties":{"from":{"type":"string"},"near":{"type":"object"}}
        }}}
    })
}

#[tokio::test]
async fn pull_relocates_the_form_schema_and_reports_its_changes() {
    let api = document();
    let provider = OpenApi::default();
    let run = sdk::pull_new(&provider, KIND_32, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    let input = &obi["operations"]["sales"]["input"];
    assert_eq!(input["required"], json!(["filter"]));
    assert_eq!(input["properties"]["filter"]["$ref"], "#/schemas/Filter");
    assert_eq!(
        obi["schemas"]["Filter"],
        api["components"]["schemas"]["Filter"]
    );
    let check = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let verdict = sdk::result_json(&check.result);
    assert_eq!(
        verdict["report"]["existing"][0]["status"], "current",
        "{verdict}"
    );
    obi["sources"]["api"]["data"]["document"]["components"]["schemas"]["Filter"]["required"] =
        json!(["from", "near"]);
    let check = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let verdict = sdk::result_json(&check.result);
    assert!(
        verdict["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["status"] == "stale"),
        "{verdict}"
    );
}

#[tokio::test]
async fn query_fields_are_canonical_under_their_declared_media() {
    let input = r#"{"querystring":{"filter":{"near":{"z": 1.50,"a":1e2},"from":"\u0061 +"}}}"#;
    let data = json!({"path":"/sales","method":"get"});
    for (media, value) in [("text/plain", "a+%2B"), ("application/json", "%22a+%2B%22")] {
        let source = wire::source(KIND_32, &document_with(media), None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        wire::call_bound(&provider, &source, &data, &[input], None)
            .await
            .unwrap();
        assert_eq!(
            seen.borrow_mut().pop().unwrap().target,
            format!(
                "https://example.test/sales?from={value}&near=%7B%22a%22%3A100%2C%22z%22%3A1.5%7D"
            )
        );
    }
}

/// `partMedia` makes a body's choices only, and `querystringPartMedia` a whole query's (OA32-014).
/// A member that needs a choice is refused before any request until the right member makes one.
#[tokio::test]
async fn a_member_with_an_open_type_needs_a_choice_of_its_own() {
    let input = r#"{"querystring":{"filter":{"from":"a b"}}}"#;
    for open in ["text/plain, application/json", "text/*", "*/*"] {
        let source = wire::source(KIND_32, &document_with(open), None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let call = async |member: Option<(&str, Value)>| {
            let mut data = json!({"path":"/sales","method":"get"});
            if let Some((name, choices)) = member {
                data[name] = choices;
            }
            let request = sdk::request(KIND_32, &source.data, &data, None);
            let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
            let why = why.map(|why| sdk::openapi(&why).refusal().unwrap().clone());
            assert_eq!(result.is_err(), why.is_some(), "{result:?}");
            (
                why,
                seen.borrow_mut()
                    .drain(..)
                    .map(|w| w.target)
                    .collect::<Vec<_>>(),
            )
        };
        for member in [
            None,
            Some(("partMedia", json!({"from":"text/plain"}))),
            Some(("querystringPartMedia", json!({}))),
        ] {
            let (why, sent) = call(member).await;
            let why = why.unwrap();
            assert!(sent.is_empty(), "{sent:?}");
            assert_eq!(why.class(), Some(RefusalClass::CannotBeSent), "{why}");
            assert!(
                why.message()
                    .unwrap()
                    .contains("the binding's querystringPartMedia must"),
                "{why}"
            );
            assert_eq!(why.remedy().kind(), "bindingData");
            assert_eq!(why.remedy().target(), "/querystringPartMedia/from");
        }
        let (why, sent) = call(Some(("querystringPartMedia", json!({"from":"text/plain"})))).await;
        assert!(why.is_none(), "{why:?}");
        assert_eq!(sent, ["https://example.test/sales?from=a+b"]);
        // A type no entry of the declaration admits, and a member that needs no choice.
        for (choices, at) in [
            (json!({"from":"image"}), None),
            (json!({"from":"image/*"}), None),
            (
                json!({"from":"text/plain","near":"application/json"}),
                Some("near"),
            ),
            (json!({"from":"image/png"}), Some("from")),
        ] {
            if open == "*/*" && choices["from"] == "image/png" {
                continue;
            }
            let (why, sent) = call(Some(("querystringPartMedia", choices))).await;
            let why = why.unwrap();
            assert!(sent.is_empty(), "{sent:?}");
            let (class, code, target) = match at {
                None => (
                    RefusalClass::NotValid,
                    "binding-data-invalid",
                    "/querystringPartMedia".into(),
                ),
                Some(at) => (
                    RefusalClass::Unusable,
                    "part-media-unmatched",
                    format!("/querystringPartMedia/{at}"),
                ),
            };
            assert_eq!(why.class(), Some(class), "{why}");
            assert_eq!(
                (why.code(), why.remedy().target()),
                (code, &*target),
                "{why}"
            );
        }
    }
}

/// The entries are checked with the form (OA31-078), so a call without it is sent.
#[tokio::test]
async fn whole_query_choices_wait_for_the_form() {
    let mut api = document_with("text/*");
    api["paths"]["/sales"]["get"]["parameters"][0]["required"] = json!(false);
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get","querystringPartMedia":{"from":"image/png"}});
    wire::call_bound(&provider, &source, &data, &["{}"], None)
        .await
        .unwrap();
    assert_eq!(seen.borrow()[0].target, "https://example.test/sales");
}

/// Without a form that is the whole query, `querystringPartMedia` makes the binding unusable, also
/// beside a form body with that member; an earlier edition does not define it.
#[tokio::test]
async fn whole_query_choices_need_a_whole_query_form() {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let form = json!({"schema":{"type":"object","properties":{"from":{"type":"string"}}},
        "encoding":{"from":{"contentType":"text/*"}}});
    let mut json_query = document();
    json_query["paths"]["/sales"]["get"]["parameters"][0]["content"] =
        json!({"application/json":{}});
    let mut body = document();
    let mut post = body["paths"]["/sales"]["get"].take();
    post["parameters"] = json!([]);
    post["requestBody"] = json!({"content":{(FORM):form}});
    body["paths"]["/sales"] = json!({"post":post});
    let mut earlier = body.clone();
    earlier["openapi"] = json!("3.1.2");
    for (kind, api, method, class, code) in [
        (
            KIND_32,
            &json_query,
            "get",
            RefusalClass::Unusable,
            "part-media-unmatched",
        ),
        (
            KIND_32,
            &body,
            "post",
            RefusalClass::Unusable,
            "part-media-unmatched",
        ),
        (
            KIND_31,
            &earlier,
            "post",
            RefusalClass::NotValid,
            "binding-data-invalid",
        ),
    ] {
        let data =
            json!({"path":"/sales","method":method,"querystringPartMedia":{"from":"text/plain"}});
        let request = sdk::request(kind, &sdk::source_data(api, None), &data, None);
        let input = if method == "get" {
            r#"{"querystring":{"filter":{}}}"#
        } else {
            "{}"
        };
        let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
        assert!(result.is_err());
        let why = why.unwrap();
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(
            (refusal.class(), refusal.code()),
            (Some(class), code),
            "{refusal}"
        );
        assert_eq!(
            refusal.remedy().target(),
            "/querystringPartMedia",
            "{refusal}"
        );
    }
    assert!(seen.borrow().is_empty());
}

/// A pull chooses the first concrete type, keeps an author's matching choice, and withholds an
/// operation only where it can choose none for a member the call must send.
#[tokio::test]
async fn a_pull_proposes_whole_query_choices_and_keeps_an_authors() {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let api = document_with("text/plain, application/json");
    let source = wire::source(KIND_32, &api, None);
    let run = sdk::pull_new(&provider, KIND_32, &source.data)
        .await
        .ok()
        .unwrap();
    let pulled = sdk::result_json(&run.result);
    let data = &pulled["additions"]["bindings"]["sales.api"]["data"];
    assert_eq!(
        data["querystringPartMedia"],
        json!({"from":"text/plain"}),
        "{pulled}"
    );
    assert!(data["partMedia"].is_null(), "{pulled}");
    let said = r#"Pull chose \"text/plain\" for the whole-query member \"from\". The binding's querystringPartMedia can also choose from"#;
    assert!(pulled["report"].to_string().contains(said), "{pulled}");
    wire::call_bound(
        &provider,
        &source,
        data,
        &[r#"{"filter":{"from":"a b"}}"#],
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        seen.borrow_mut().pop().unwrap().target,
        "https://example.test/sales?from=a+b"
    );

    // The next pull finds nothing to change, with pull's choice or with the author's own.
    let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    for choice in ["text/plain", "application/json"] {
        obi["bindings"]["sales.api"]["data"]["querystringPartMedia"] = json!({"from":choice});
        let next = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        let next = sdk::result_json(&next.result);
        assert_eq!(next["report"]["existing"][0]["status"], "current", "{next}");
    }
    // One that matches nothing is replaced, and the pull says what it was.
    obi["bindings"]["sales.api"]["data"]["querystringPartMedia"] = json!({"from":"image/png"});
    let next = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let next = sdk::result_json(&next.result);
    let entry = &next["report"]["existing"][0];
    assert_ne!(entry["status"], "current", "{next}");

    for open in ["text/*", "*/*"] {
        let mut api = document_with(open);
        let data = sdk::source_data(&api, None);
        let pulled = sdk::result_json(&sdk::pulled(&provider, KIND_32, &data).await);
        assert!(
            pulled["additions"]["bindings"]["sales.api"].is_null(),
            "{pulled}"
        );
        assert!(
            pulled["report"]
                .to_string()
                .contains("querystringPartMedia must"),
            "{pulled}"
        );
        // The query without that member still goes.
        api["components"]["schemas"]["Filter"]["required"] = json!([]);
        let source = wire::source(KIND_32, &api, None);
        let pulled = sdk::result_json(&sdk::pulled(&provider, KIND_32, &source.data).await);
        let data = &pulled["additions"]["bindings"]["sales.api"]["data"];
        assert!(
            data.is_object() && data["querystringPartMedia"].is_null(),
            "{pulled}"
        );
        assert!(
            pulled["report"]
                .to_string()
                .contains("querystringPartMedia must"),
            "{pulled}"
        );
        wire::call_bound(
            &provider,
            &source,
            data,
            &[r#"{"filter":{"near":{"a":1}}}"#],
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            seen.borrow_mut().pop().unwrap().target,
            "https://example.test/sales?near=%7B%22a%22%3A1%7D"
        );
    }
}

/// An author's choice for a range lets a pull judge the operation it withholds otherwise.
#[tokio::test]
async fn an_authored_choice_for_a_range_is_kept_by_a_pull() {
    let provider = OpenApi::default();
    let run = sdk::pull_new(
        &provider,
        KIND_32,
        &sdk::source_data(&document_with("text/plain"), None),
    )
    .await
    .ok()
    .unwrap();
    let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    obi["sources"]["api"]["data"]["document"] = document_with("text/*");
    obi["bindings"]["sales.api"]["data"]["querystringPartMedia"] = json!({"from":"text/csv"});
    let next = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    let next = sdk::result_json(&next.result);
    assert_eq!(next["report"]["existing"][0]["status"], "current", "{next}");
    assert!(
        !next["report"]
            .to_string()
            .contains("querystringPartMedia must"),
        "{next}"
    );
}

#[tokio::test]
async fn only_effective_query_declarations_own_the_query() {
    let mut api = document();
    let mut inherited = api["paths"]["/sales"]["get"]["parameters"][0].clone();
    inherited["content"][FORM] =
        json!({"schema":{"type":"object","properties":{"old":{"type":"string"}}}});
    for (parameter, available) in [
        (inherited.clone(), true),
        (
            {
                inherited["name"] = json!("other");
                inherited
            },
            false,
        ),
        (
            json!({"in":"query","name":"page","schema":{"type":"integer"}}),
            false,
        ),
    ] {
        api["paths"]["/sales"]["parameters"] = json!([parameter]);
        let source = wire::source(KIND_32, &api, None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let result = sdk::result_json(&sdk::pulled(&provider, KIND_32, &source.data).await);
        let binding = &result["additions"]["bindings"]["sales.api"]["data"];
        assert_eq!(binding.is_object(), available, "{result}");
        let input = r#"{"querystring":{"filter":{"from":"x"}}}"#;
        let data = json!({"path":"/sales","method":"get"});
        let call = wire::call_bound(&provider, &source, &data, &[input], None).await;
        assert_eq!(call.is_ok(), available, "{call:?}");
        assert_eq!(seen.borrow().len(), usize::from(available));
        if available {
            assert_eq!(seen.borrow()[0].target, "https://example.test/sales?from=x");
        }
    }
}

#[tokio::test]
async fn whole_query_and_body_use_their_own_named_encodings() {
    let mut api = document();
    let mut post = api["paths"]["/sales"]["get"].take();
    post["requestBody"] = json!({"required":true,"content":{(FORM):{
        "schema":{"type":"object","properties":{"tag":{"type":"string"},"from":{"type":"string"}}},
        "encoding":{"tag":{"contentType":"application/json, text/plain"}}
    }}});
    api["paths"]["/sales"] = json!({"post":post});
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let result = sdk::result_json(&sdk::pulled(&provider, KIND_32, &source.data).await);
    let data = &result["additions"]["bindings"]["sales.api"]["data"];
    assert_eq!(data["partMedia"], json!({"tag":"application/json"}));
    let input = r#"{"filter":{"from":"x"},"payload":{"tag":"y","from":"z"}}"#;
    wire::call_bound(&provider, &source, data, &[input], None)
        .await
        .unwrap();
    let got = seen.borrow_mut().pop().unwrap();
    assert_eq!(got.target, "https://example.test/sales?from=x");
    assert_eq!(got.body.as_deref(), Some("from=z&tag=%22y%22"));
}

#[tokio::test]
async fn reusable_media_retains_constraints_and_excluded_media_send_nothing() {
    let mut api = document();
    let media = api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM].take();
    api["components"]["mediaTypes"] = json!({"Search":media});
    api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM] =
        json!({"$ref":"#/components/mediaTypes/Search"});
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let result =
        sdk::result_json(&sdk::pulled(&provider, KIND_32, &sdk::source_data(&api, None)).await);
    assert_eq!(
        result["additions"]["operations"]["sales"]["input"]["properties"]["filter"]["$ref"],
        "#/schemas/Filter",
        "{result}"
    );
    // Positional encodings beside `encoding` are a conflict. An `itemSchema` describes the
    // items of a sequential media type alone (OA32-041), so here it changes nothing.
    for (field, sent) in [("itemEncoding", 0), ("itemSchema", 1)] {
        let mut changed = api.clone();
        changed["components"]["mediaTypes"]["Search"][field] = json!({});
        let source = wire::source(KIND_32, &changed, None);
        let input = r#"{"querystring":{"filter":{"from":"x"}}}"#;
        let data = json!({"path":"/sales","method":"get"});
        let result = wire::call_bound(&provider, &source, &data, &[input], None).await;
        assert_eq!(result.is_ok(), sent == 1, "{field}: {result:?}");
        assert_eq!(seen.borrow_mut().drain(..).count(), sent, "{field}");
    }
}

#[tokio::test]
async fn a_shared_name_has_a_choice_for_the_body_and_one_for_the_query() {
    let mut api = document_with("text/plain, application/json");
    let mut post = api["paths"]["/sales"]["get"].take();
    post["requestBody"] = json!({"required":true,"content":{(FORM):{
        "schema":{"type":"object","required":["from"],"properties":{"from":{"type":"string"}}},
        "encoding":{"from":{"contentType":"application/json, text/plain"}}
    }}});
    api["paths"]["/sales"] = json!({"post":post});
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let result = sdk::result_json(&sdk::pulled(&provider, KIND_32, &source.data).await);
    let data = &result["additions"]["bindings"]["sales.api"]["data"];
    assert_eq!(data["partMedia"], json!({"from":"application/json"}));
    assert_eq!(data["querystringPartMedia"], json!({"from":"text/plain"}));
    let input = r#"{"filter":{"from":"x"},"payload":{"from":"y"}}"#;
    wire::call_bound(&provider, &source, data, &[input], None)
        .await
        .unwrap();
    let got = seen.borrow_mut().pop().unwrap();
    assert_eq!(got.target, "https://example.test/sales?from=x");
    assert_eq!(got.body.as_deref(), Some("from=%22y%22"));
}

#[tokio::test]
async fn a_null_query_member_is_left_out_and_not_sent_as_text() {
    let mut api = document_with("application/json");
    api["components"]["schemas"]["Filter"]["properties"]["from"] = json!({});
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    for (value, query) in [
        (json!("x"), "from=%22x%22"),
        (Value::Null, ""),
        (json!(["x", null]), "from=%22x%22"),
        (json!([null]), ""),
        (json!("null"), "from=%22null%22"),
    ] {
        let input = json!({"querystring":{"filter":{"from":value}}}).to_string();
        wire::call_bound(&provider, &source, &data, &[&input], None)
            .await
            .unwrap();
        assert_eq!(
            seen.borrow_mut().pop().unwrap().target,
            format!("https://example.test/sales?{query}")
        );
    }
}

#[tokio::test]
async fn json_whole_query_is_one_document_not_an_outer_pair() {
    let mut api = document();
    api["paths"]["/sales"]["get"]["parameters"][0]["content"] =
        json!({"application/json":{"schema":{}}});
    let src = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    for (input, expected) in [
        (
            r#"{"querystring":{"filter":{"numbers":[1,2],"flag":null}}}"#,
            "%7B%22flag%22%3Anull%2C%22numbers%22%3A%5B1%2C2%5D%7D",
        ),
        (
            r#"{"querystring":{"filter":"a&b=+ ?#%2F"}}"#,
            "%22a%26b%3D%2B%20%3F%23%252F%22",
        ),
        (
            r#"{"querystring":{"filter":9007199254740993}}"#,
            "9007199254740993",
        ),
        (r#"{"querystring":{"filter":null}}"#, "null"),
        (r#"{"querystring":{"filter":[]}}"#, "%5B%5D"),
    ] {
        wire::call_bound(&provider, &src, &data, &[input], None)
            .await
            .unwrap();
        assert_eq!(
            seen.borrow_mut().pop().unwrap().target,
            format!("https://example.test/sales?{expected}")
        );
    }
    assert!(
        wire::call_bound(&provider, &src, &data, &["{}"], None)
            .await
            .is_err()
    );
    assert!(seen.borrow().is_empty());
    let run = sdk::pull_new(&provider, KIND_32, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    let obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    assert_eq!(
        obi["operations"]["sales"]["input"]["required"],
        json!(["filter"])
    );
    assert_eq!(
        obi["operations"]["sales"]["input"]["properties"]["filter"],
        json!({})
    );
    assert_eq!(
        obi["bindings"]["sales.api"]["data"]["input"]["querystring"]["filter"],
        "filter"
    );
}

#[tokio::test]
async fn a_supplied_json_query_cannot_be_mixed_with_a_query_key() {
    let api = json_with_key();
    let ctx = json!({"credentials":{"https://example.test":{"key":"example"}}});
    let src = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    let invalid = wire::call_bound(
        &provider,
        &src,
        &data,
        &[r#"{"querystring":{"filter":{"token":"other"}}}"#],
        Some(&ctx),
    )
    .await;
    assert!(invalid.is_err());
    assert!(seen.borrow().is_empty());
    wire::call_bound(&provider, &src, &data, &["{}"], Some(&ctx))
        .await
        .unwrap();
    assert_eq!(
        seen.borrow_mut().pop().unwrap().target,
        "https://example.test/sales?token=example"
    );
}

fn json_with_key() -> Value {
    let mut api = document();
    let param = &mut api["paths"]["/sales"]["get"]["parameters"][0];
    param["content"] = json!({"application/json":{}});
    param["required"] = json!(false);
    api["components"]["securitySchemes"] =
        json!({"key":{"type":"apiKey","in":"query","name":"token"}});
    api["security"] = json!([{"key":[]}]);
    api
}
const JSON_NULL: &str = r#"{"querystring":{"filter":null}}"#;

#[tokio::test]
async fn occupied_query_refuses_impossible_challenges_and_distinguishes_preflight_facts() {
    use openbindings_openapi::Preflight;
    let mut api = json_with_key();
    let src = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    for text in [JSON_NULL, r#"{"querystring":{"filter":{"token":"other"}}}"#] {
        let error = wire::call_bound(&provider, &src, &data, &[text], None)
            .await
            .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
    }
    let error = wire::call_bound(&provider, &src, &data, &["{}"], None)
        .await
        .unwrap_err();
    let choices = sdk::alternatives(&sdk::challenge(&error));
    assert_eq!(sdk::credentials(&choices[0]), ["key"]);
    let preflight = |source: &wire::Source, binding: &Value| {
        sdk::checked_preflight(
            &provider,
            &sdk::request(KIND_32, &source.data, binding, None),
        )
        .unwrap()
    };
    assert!(matches!(preflight(&src, &data), Preflight::Challenge(_)));
    api["paths"]["/sales"]["get"]["parameters"][0]["required"] = json!(true);
    let required = wire::source(KIND_32, &api, None);
    assert!(matches!(preflight(&required, &data), Preflight::Refused(_)));
    let mut api = json_with_key();
    api["paths"]["/sales?fixed=yes"] = api["paths"]
        .as_object_mut()
        .unwrap()
        .remove("/sales")
        .unwrap();
    let fixed = wire::source(KIND_32, &api, None);
    let binding = json!({"path":"/sales?fixed=yes","method":"get"});
    let error = wire::call_bound(&provider, &fixed, &binding, &[JSON_NULL], None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "ERR_REFUSED");
    let error = wire::call_bound(&provider, &fixed, &binding, &["{}"], None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "CONTEXT_REQUIRED");
    assert!(seen.borrow().is_empty());
}

#[tokio::test]
async fn occupied_query_only_offers_viable_alternatives_and_preserves_explicit_choice() {
    let mut api = json_with_key();
    api["components"]["securitySchemes"]["header"] =
        json!({"type":"apiKey","in":"header","name":"X-Key"});
    api["security"] = json!([{"key":[]},{"header":[]},{"key":[],"header":[]}]);
    let src = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    let check = |error: &openbindings_invocation::InvocationError| {
        let choices = sdk::alternatives(&sdk::challenge(error));
        assert_eq!(choices.len(), 1);
        assert_eq!(sdk::selected(&choices[0]), ["header"]);
        assert_eq!(sdk::credentials(&choices[0]), ["header"]);
    };
    let mut explicit = json!({"security":["key"],"credentials":{"https://example.test":{"key":"query-value","header":"header-value"}}});
    for ctx in [None, Some(&explicit)] {
        let error = wire::call_bound(&provider, &src, &data, &[JSON_NULL], ctx)
            .await
            .unwrap_err();
        check(&error);
        assert!(seen.borrow().is_empty());
    }
    explicit.as_object_mut().unwrap().remove("security");
    wire::call_bound(&provider, &src, &data, &[JSON_NULL], Some(&explicit))
        .await
        .unwrap();
    let sent = seen.borrow_mut().pop().unwrap();
    assert_eq!(sent.target, "https://example.test/sales?null");
    assert_eq!(sent.header("x-key"), Some("header-value"));
    let rejected = OpenApi::default().with_transport(wire::host_status(seen.clone(), 401));
    let error = wire::call_bound(&rejected, &src, &data, &[JSON_NULL], Some(&explicit))
        .await
        .unwrap_err();
    check(&error);
    assert_eq!(seen.borrow().len(), 1);
}

#[tokio::test]
async fn occupancy_can_change_the_challenge() {
    use openbindings_openapi::{Options, Preflight};
    let mut api = json_with_key();
    api["components"]["securitySchemes"]["header"] =
        json!({"type":"apiKey","in":"header","name":"X-Key"});
    api["security"] = json!([{"key":[]},{"header":[]},{"key":[],"header":[]}]);
    api["servers"] =
        json!([{"url":"https://example.test/{p}","variables":{"p":{"default":"longdestination"}}}]);
    let src = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let mut options = Options::default();
    options.limits.target_bytes = 40;
    let provider = OpenApi::new(options)
        .unwrap()
        .with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    let explicit = json!({"security":["key"],"credentials":{"https://example.test":{"key":"query-value","header":"header-value"}}});
    let req = sdk::request(KIND_32, &src.data, &data, Some(&explicit));
    assert!(matches!(
        sdk::checked_preflight(&provider, &req).unwrap(),
        Preflight::Ready
    ));
    let err = wire::call_bound(&provider, &src, &data, &[JSON_NULL], Some(&explicit))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "CONTEXT_REQUIRED");
    let challenge = sdk::challenge(&err);
    let choices = sdk::alternatives(&challenge);
    assert_eq!(choices.len(), 1);
    assert_eq!(sdk::selected(&choices[0]), ["header"]);
    assert!(seen.borrow().is_empty());
    let reply = json!({"server":{"variables":{"p":"x"}},"security":["header"],"credentials":{"https://example.test":{"header":"header-value"}}});
    let proof = sdk::conformant(
        &json!({"openbindings":"0.2.0","operations":{"verify":{"input":challenge["schema"]}}})
            .to_string(),
    );
    let check = proof
        .operation("verify")
        .unwrap()
        .input()
        .unwrap()
        .prepare(
            &openbindings_json_schema_evaluator::DefaultEvaluator::new(),
            &openbindings::ExternalSchemas::default(),
        )
        .unwrap();
    let answer = openbindings::JsonValue::parse(reply.to_string()).unwrap();
    assert!(matches!(
        check.evaluate(&answer),
        openbindings::ValueOutcome::Satisfies
    ));
    wire::call_bound(&provider, &src, &data, &[JSON_NULL], Some(&reply))
        .await
        .unwrap();
    let sent = seen.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].target, "https://example.test/x/sales?null");
    assert_eq!(sent[0].header("x-key"), Some("header-value"));
}

/// An operation whose whole query `q` has this content, and a query key that no one requires.
fn whole(media: &str) -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title":"Items","version":"1"},
        "servers": [{"url":"https://example.test"}],
        "paths": {"/items":{"get":{
            "operationId":"items",
            "parameters":[{"in":"querystring","name":"q","content":{media:{}}}],
            "responses":{"204":{"description":"Empty"}}
        }}},
        "components":{"securitySchemes":{"key":{"type":"apiKey","in":"query","name":"token"}}},
        "security":[{},{"key":[]}]
    })
}

/// The refusal of a call or the target it sent.
async fn whole_call(
    kind: &str,
    api: &Value,
    data: &Value,
    input: &Value,
) -> Result<String, (Option<RefusalClass>, String, String)> {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(kind, &sdk::source_data(api, None), data, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let sent = seen.borrow_mut().pop();
    if result.is_ok() {
        return Ok(sent.unwrap().target);
    }
    assert!(sent.is_none());
    let why = why.unwrap();
    let refusal = sdk::openapi(&why).refusal().unwrap();
    Err((
        refusal.class(),
        refusal.code().to_owned(),
        refusal.to_string(),
    ))
}

/// Content that is no form is the whole query, percent-encoded once, without a name (OA32-014).
#[tokio::test]
async fn a_whole_query_of_text_or_octets_is_percent_encoded_once() {
    let data = json!({"path":"/items","method":"get"});
    for (media, value, query) in [
        (
            "text/plain",
            json!("a[0]=b&c=%2F \u{e9}'"),
            "a%5B0%5D%3Db%26c%3D%252F%20%C3%A9%27",
        ),
        ("text/plain", json!(""), ""),
        ("text/plain", json!(1e2), "100"),
        // Its own characters, where a form or a named parameter makes this CR LF.
        ("text/plain", json!("a\nb"), "a%0Ab"),
        ("text/plain; charset=us-ascii", json!("a"), "a"),
        ("*/*", json!("a b"), "a%20b"),
        ("text/*", json!("a b"), "a%20b"),
        ("text/csv", json!("a,b"), "a%2Cb"),
        (
            "application/jsonpath",
            json!("$.a[1:1]"),
            "%24.a%5B1%3A1%5D",
        ),
        ("application/cbor", json!("oWFhAQ=="), "%A1aa%01"),
        ("application/cbor", json!(""), ""),
    ] {
        let input = json!({"querystring":{"q":value}});
        assert_eq!(
            whole_call(KIND_32, &whole(media), &data, &input).await,
            Ok(format!("https://example.test/items?{query}")),
            "{media} {value}"
        );
    }
    let cannot = Some(RefusalClass::CannotBeSent);
    for (media, value) in [
        ("text/plain", json!({"a":1})),
        ("text/plain", json!(null)),
        ("text/plain; charset=us-ascii", json!("\u{e9}")),
        ("application/jsonpath", json!([1])),
        ("application/cbor", json!("no Base64")),
        ("application/cbor", json!(1)),
        ("multipart/mixed", json!([])),
        ("multipart/form-data", json!({})),
    ] {
        let input = json!({"querystring":{"q":value}});
        let (class, _, said) = whole_call(KIND_32, &whole(media), &data, &input)
            .await
            .unwrap_err();
        assert_eq!(class, cannot, "{media}: {said}");
    }
    // The kind writes no linkset in a query (OA32-032).
    let input = json!({"querystring":{"q":{"linkset":[]}}});
    let (class, _, said) = whole_call(KIND_32, &whole("application/linkset"), &data, &input)
        .await
        .unwrap_err();
    assert_eq!(class, Some(RefusalClass::Excluded), "{said}");
}

/// A pair beside such content would change it, so a query credential goes only without it.
#[tokio::test]
async fn a_whole_query_of_text_admits_no_query_key_beside_it() {
    let mut api = whole("text/plain");
    api["security"] = json!([{"key":[]}]);
    let source = wire::source(KIND_32, &api, None);
    let data = json!({"path":"/items","method":"get"});
    let context = json!({"credentials":{"https://example.test":{"key":"k"}}});
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let given = r#"{"querystring":{"q":"a"}}"#;
    let refused = wire::call_bound(&provider, &source, &data, &[given], Some(&context)).await;
    assert_eq!(refused.unwrap_err().code(), "ERR_REFUSED");
    assert!(seen.borrow().is_empty());
    wire::call_bound(&provider, &source, &data, &["{}"], Some(&context))
        .await
        .unwrap();
    let sent = seen.borrow_mut().pop().unwrap();
    assert_eq!(sent.target, "https://example.test/items?token=k");
}

/// `querystringEncoded` sends the content as it is, and refuses what is no query (OA32-014).
#[tokio::test]
async fn an_encoded_whole_query_is_sent_as_it_is() {
    let data = json!({"path":"/items","method":"get","querystringEncoded":true});
    for (media, value, query) in [
        ("text/plain", "a%5B0%5D=b&c=d", "a%5B0%5D=b&c=d"),
        ("text/plain", "a='b'", "a=%27b%27"),
        ("text/plain", "", ""),
        ("application/jsonpath", "%24.a", "%24.a"),
        ("application/vnd.example.query", "YT0lMjY=", "a=%26"),
    ] {
        let input = json!({"querystring":{"q":value}});
        assert_eq!(
            whole_call(KIND_32, &whole(media), &data, &input).await,
            Ok(format!("https://example.test/items?{query}")),
            "{media}"
        );
    }
    let bad = [
        "a=b c", "a=5%", "a=%2", "a=%zz", "a#b", "\u{e9}", "a[0]=b", "a\nb",
    ];
    for value in bad {
        let input = json!({"querystring":{"q":value}});
        let (class, code, said) = whole_call(KIND_32, &whole("text/plain"), &data, &input)
            .await
            .unwrap_err();
        assert_eq!(
            (class, &*code),
            (
                Some(RefusalClass::CannotBeSent),
                "parameter-value-unsendable"
            ),
            "{said}"
        );
        // A refusal repeats no value.
        assert!(!said.contains(value), "{said}");
    }
    // The octets that Base64 holds are checked, not its text.
    let input = json!({"querystring":{"q":"YSBi"}});
    let refused = whole_call(KIND_32, &whole("application/cbor"), &data, &input).await;
    assert_eq!(refused.unwrap_err().0, Some(RefusalClass::CannotBeSent));

    // The kind writes these types itself, and another operation has no whole query.
    let mut none = whole("text/plain");
    none["paths"]["/items"]["get"]["parameters"] = json!([]);
    for api in [
        whole("application/json"),
        whole(FORM),
        whole("multipart/mixed"),
        none,
    ] {
        let (class, code, said) = whole_call(KIND_32, &api, &data, &json!({}))
            .await
            .unwrap_err();
        assert_eq!(
            (class, &*code),
            (
                Some(RefusalClass::Unusable),
                "querystring-encoded-unmatched"
            ),
            "{said}"
        );
    }
    let mut earlier = whole("text/plain");
    earlier["openapi"] = json!("3.1.2");
    earlier["paths"]["/items"]["get"]["parameters"] = json!([]);
    let mut off = data.clone();
    off["querystringEncoded"] = json!(false);
    for (kind, api, data) in [
        (KIND_31, &earlier, &data),
        (KIND_32, &whole("text/plain"), &off),
    ] {
        let (class, code, said) = whole_call(kind, api, data, &json!({})).await.unwrap_err();
        assert_eq!(
            (class, &*code),
            (Some(RefusalClass::NotValid), "binding-data-invalid"),
            "{said}"
        );
    }

    // OA31-043 rejects an unknown slot before OA32-014 checks any query value.
    let source = sdk::source_data(&whole("text/plain"), None);
    let preflight = |slot: Value| {
        let mut binding = data.clone();
        binding["input"] = json!({"querystring":{"q":slot}});
        let request = sdk::request(KIND_32, &source, &binding, None);
        sdk::checked_preflight(&OpenApi::default(), &request).unwrap()
    };
    use openbindings_openapi::Preflight;
    for (slot, class, code, target) in [
        (
            json!({"value":"a b"}),
            RefusalClass::NotValid,
            "binding-data-invalid",
            "/input/querystring/q",
        ),
        (
            json!({"const":"a b"}),
            RefusalClass::CannotBeSent,
            "parameter-value-unsendable",
            "/input/querystring/q/const",
        ),
    ] {
        let outcome = preflight(slot);
        let Preflight::Refused(why) = outcome else {
            panic!("expected a refusal, got {outcome:?}");
        };
        assert_eq!(why.class(), Some(class));
        assert_eq!(why.code(), code);
        assert_eq!(why.remedy().kind(), "bindingData");
        assert_eq!(why.remedy().target(), target);
    }

    // A valid constant is already encoded. No second pass escapes its percent sign.
    let encoded = json!({"const":"a%20b"});
    assert!(matches!(preflight(encoded.clone()), Preflight::Ready));
    let mut constant = data.clone();
    constant["input"] = json!({"querystring":{"q":encoded}});
    assert_eq!(
        whole_call(KIND_32, &whole("text/plain"), &constant, &json!({})).await,
        Ok("https://example.test/items?a%20b".to_owned())
    );
}

/// Pull keeps an author's `querystringEncoded` and takes it out where the kind writes the
/// content itself.
#[tokio::test]
async fn a_pull_keeps_querystring_encoded_while_it_applies() {
    let provider = OpenApi::default();
    let source = sdk::source_data(&whole("application/cbor"), None);
    let run = sdk::pull_new(&provider, KIND_32, &source)
        .await
        .ok()
        .unwrap();
    let mut obi: Value = serde_json_compat::from_str(&run.text()).unwrap();
    assert_eq!(
        obi["operations"]["items"]["input"]["properties"]["q"],
        json!({"type":"string","contentEncoding":"base64"})
    );
    let encoded = |obi: &Value| obi["bindings"]["items.api"]["data"]["querystringEncoded"].clone();
    assert_eq!(encoded(&obi), json!(null));
    obi["bindings"]["items.api"]["data"]["querystringEncoded"] = json!(true);
    let pull = async |obi: &Value| {
        let run = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        sdk::result_json(&run.result)
    };
    let kept = pull(&obi).await;
    assert_eq!(kept["report"]["existing"][0]["status"], "current", "{kept}");
    let query =
        &mut obi["sources"]["api"]["data"]["document"]["paths"]["/items"]["get"]["parameters"][0];
    query["content"] = json!({"application/json":{}});
    let changed = pull(&obi).await;
    let entry = &changed["report"]["existing"][0];
    assert_ne!(entry["status"], "current", "{changed}");
    assert!(
        entry.to_string().contains("querystringEncoded"),
        "{changed}"
    );
}

/// OA32-030: a nested form is written from an object, and only a string whose schema declares a
/// `contentEncoding` is its own text.
#[tokio::test]
async fn a_string_for_a_nested_form_needs_a_declared_coding() {
    let coded = || json!({"type":"string","contentEncoding":"base64"});
    let object = || json!({"type":"object"});
    let list = |items: Value| json!({"type":"array","items":items});
    let string = json!("YWI=");
    let own = "from=YWI%3D";
    let cases = [
        (json!({"type":"string"}), string.clone(), None),
        (json!({}), string.clone(), None),
        (object(), string.clone(), None),
        (list(object()), json!([{"b":"1"}, "YWI="]), None),
        // The coding of an array's items says nothing of a string in its place.
        (list(coded()), string.clone(), None),
        // One that does not resolve declares nothing.
        (
            json!({"$ref":"#/components/schemas/None"}),
            string.clone(),
            None,
        ),
        (coded(), string.clone(), Some(own)),
        (
            json!({"anyOf":[object(), coded()]}),
            string.clone(),
            Some(own),
        ),
        (json!({"allOf":[coded()]}), string.clone(), Some(own)),
        (list(coded()), json!(["YWI="]), Some(own)),
        (object(), json!({"b":"1"}), Some("from=b%3D1")),
        (
            json!({}),
            json!({"l":["p", "q"]}),
            Some("from=l%3Dp%26l%3Dq"),
        ),
    ];
    for (declared, choice) in [(FORM, None), ("application/*", Some(FORM))] {
        for (schema, value, query) in &cases {
            let mut api = document_with(declared);
            api["components"]["schemas"]["Filter"]["properties"]["from"] = schema.clone();
            let source = wire::source(KIND_32, &api, None);
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let mut data = json!({"path":"/sales","method":"get"});
            if let Some(choice) = choice {
                data["querystringPartMedia"] = json!({"from":choice});
            }
            let input = json!({"querystring":{"filter":{"from":value}}}).to_string();
            let sent = wire::call_bound(&provider, &source, &data, &[&input], None).await;
            let target = seen.borrow_mut().pop().map(|request| request.target);
            let expected = query.map(|query| format!("https://example.test/sales?{query}"));
            assert_eq!(target, expected, "{declared} {schema} {value}");
            assert_eq!(sent.is_ok(), query.is_some(), "{declared} {schema} {value}");
        }
    }
}

/// The schema of `additionalProperties` stands for a member that `properties` does not name.
#[tokio::test]
async fn an_additional_member_with_a_coding_is_its_own_text() {
    let mut api = document_with(FORM);
    api["components"]["schemas"]["Filter"] =
        json!({"type":"object","additionalProperties":{"contentEncoding":"base64"}});
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get"});
    let input = r#"{"querystring":{"filter":{"from":"YWI="}}}"#;
    wire::call_bound(&provider, &source, &data, &[input], None)
        .await
        .unwrap();
    let target = seen.borrow_mut().pop().unwrap().target;
    assert_eq!(target, "https://example.test/sales?from=YWI%3D");
}

/// A supplied URL form shares the field with its query key (OA32-014,
/// OA31-098). A key supplies text even when that text looks like Base64.
fn nested_key() -> Value {
    let mut api = document_with(FORM);
    let op = &mut api["paths"]["/sales"]["get"];
    op["parameters"][0]["required"] = json!(false);
    op["parameters"][0]["content"][FORM]["schema"] = json!({
        "type":"object", "properties":{"from":{"type":"object","properties":{"a":{"type":"string"}}}}
    });
    op["parameters"].as_array_mut().unwrap().push(json!({
        "name":"Token", "in":"header", "schema":{"type":"string"}
    }));
    api["components"]["securitySchemes"] = json!({
        "First":{"type":"apiKey","in":"header","name":"Token"},
        "Second":{"type":"apiKey","in":"query","name":"from"}
    });
    api["security"] = json!([{"First":[],"Second":[]}]);
    api
}

async fn refused_nested_key(key: Option<&str>) {
    check_nested_variant(&nested_key(), key).await;
}

#[tokio::test]
async fn a_nested_query_key_with_redundant_minimum() {
    let mut api = nested_key();
    api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["schema"]["minProperties"] =
        json!(0);
    check_nested_variant(&api, Some("YWI=")).await;
}

#[tokio::test]
async fn a_nested_query_key_with_duplicate_alternatives() {
    let mut api = nested_key();
    api["security"] = json!([{"First":[],"Second":[]},{"First":[],"Second":[]}]);
    check_nested_variant(&api, Some("YWI=")).await;
}

async fn check_nested_variant(api: &Value, key: Option<&str>) {
    let data = json!({"path":"/sales","method":"get"});
    let source = sdk::source_data(api, None);
    let context = key.map(|v| json!({"credentials":{"https://example.test":{"Second":v}}}));
    for marker in ["ordinary", "OA32", "OA32-030"] {
        let input = json!({"header":{"Token":marker},"querystring":{"filter":{}}});
        let req = sdk::request(KIND_32, &source, &data, context.as_ref());
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        // Before input, the caller could omit the form or supply an object.
        assert!(!matches!(
            sdk::checked_preflight(&provider, &req).unwrap(),
            openbindings_openapi::Preflight::Refused(_)
        ));
        let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
        assert!(seen.borrow().is_empty(), "a string reached the receiver");
        let error = result.unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED");
        assert!(error.data().is_none());
        let why = why.unwrap();
        let r = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(r.code(), "credential-unsendable");
        assert_eq!(r.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(r.remedy().kind(), "ruledLimit");
        assert_eq!(r.remedy().target(), "OA32-030");
        let message = r.message().unwrap();
        assert!(message.contains("Second") && message.contains("OA32-030"));
        assert!(!message.contains("second-marker") && !message.contains("YWI="));
    }
}

#[tokio::test]
async fn a_nested_query_key_cannot_be_sent_as_finished_base64() {
    refused_nested_key(Some("YWI=")).await;
}

#[tokio::test]
async fn a_nested_query_key_refusal_identifies_the_rule() {
    refused_nested_key(Some("second-marker")).await;
}

#[tokio::test]
async fn a_nested_query_key_cannot_be_repaired_by_a_login() {
    refused_nested_key(None).await;
}

#[tokio::test]
async fn a_nested_query_key_leaves_other_representations_alone() {
    let data = json!({"path":"/sales","method":"get"});
    let ctx = json!({"credentials":{"https://example.test":{"Second":"YWI="}}});
    let mut coded = nested_key();
    coded["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["schema"]["properties"]["from"] =
        json!({"type":"string","contentEncoding":"base64"});
    let mut anonymous = nested_key();
    anonymous["security"] = json!([{"First":[],"Second":[]},{}]);
    let mut choose = ctx.clone();
    choose["security"] = json!([]);
    let direct = json!({"header":{"Token":"ordinary"}});
    let supplied = json!({"header":{"Token":"ordinary"},"querystring":{"filter":{}}});
    let object = json!({"header":{"Token":"ordinary"},"querystring":{"filter":{"from":{"a":"1"}}}});
    for (api, input, context, target) in [
        (nested_key(), direct, &ctx, "sales?from=YWI%3D"),
        (nested_key(), object, &ctx, "sales?from=a%3D1"),
        (coded, supplied.clone(), &ctx, "sales?from=YWI%3D"),
        (anonymous, supplied, &choose, "sales?"),
    ] {
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let source = sdk::source_data(&api, None);
        let req = sdk::request(KIND_32, &source, &data, Some(context));
        let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
        assert!(result.is_ok() && why.is_none(), "{why:?}");
        let calls = seen.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].target, format!("https://example.test/{target}"));
        assert_eq!(calls[0].method, "GET");
        assert_eq!(calls[0].header("token"), Some("ordinary"));
        assert!(calls[0].body.is_none());
    }
}

fn form_schema(api: &mut Value) -> &mut Value {
    &mut api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["schema"]
}

#[tokio::test]
async fn coding_of_nested_key_is_not_created_by_annotations() {
    let mut api = nested_key();
    form_schema(&mut api)["deprecated"] = json!(false);
    check_nested_variant(&api, Some("YWI=")).await;
    check_nested_variant(&api, None).await;
    let mut api = nested_key();
    form_schema(&mut api)["properties"]["from"]["readOnly"] = json!(false);
    check_nested_variant(&api, Some("YWI=")).await;
}

#[tokio::test]
async fn coding_of_nested_key_follows_the_property_schema() {
    for schema in [
        json!({"type":"string"}),
        json!({"allOf":[{"type":"string"}]}),
        json!({"type":"array","items":{"contentEncoding":"base64"}}),
    ] {
        let mut api = nested_key();
        api["components"]["schemas"]["Inner"] = schema;
        form_schema(&mut api)["properties"]["from"] = json!({"$ref":"#/components/schemas/Inner"});
        check_nested_variant(&api, Some("YWI=")).await;
    }
}

#[tokio::test]
async fn coding_of_nested_key_ignores_unrelated_coding() {
    let mut api = nested_key();
    form_schema(&mut api)["properties"]["from"] = json!({"type":"string"});
    form_schema(&mut api)["patternProperties"] = json!({"^other$":{"contentEncoding":"base64"}});
    form_schema(&mut api)["additionalProperties"] = json!({"contentEncoding":"base64"});
    check_nested_variant(&api, Some("YWI=")).await;
}

#[tokio::test]
async fn coding_of_nested_key_allows_applicable_coding_for_either_supplier() {
    for variant in ["ref", "allOf", "pattern", "both-refs"] {
        let mut api = nested_key();
        let coded = json!({"type":"string","contentEncoding":"base64"});
        api["components"]["schemas"]["Inner"] = coded.clone();
        api["components"]["schemas"]["Plain"] = json!({"type":"string"});
        let s = form_schema(&mut api);
        s["properties"]["from"] = match variant {
            "ref" => json!({"$ref":"#/components/schemas/Inner"}),
            "both-refs" => json!({
                "$dynamicRef":"#/components/schemas/Plain",
                "$ref":"#/components/schemas/Inner"
            }),
            "allOf" => json!({"allOf":[coded]}),
            _ => {
                s["patternProperties"] = json!({"^from$":coded});
                json!({"type":"string"})
            }
        };
        let ctx = json!({"credentials":{"https://example.test":{"Second":"YWI="}}});
        let source = sdk::source_data(&api, None);
        let data = json!({"method":"get","path":"/sales"});
        for (fields, context) in [(json!({"from":"YWI="}), None), (json!({}), Some(&ctx))] {
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let input = json!({"querystring":{"filter":fields},"header":{"Token":"ordinary"}});
            let req = sdk::request(KIND_32, &source, &data, context);
            let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
            assert!(result.is_ok() && why.is_none(), "{variant}: {why:?}");
            let calls = seen.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].target, "https://example.test/sales?from=YWI%3D");
            assert_eq!(calls[0].header("token"), Some("ordinary"));
            assert_eq!(calls[0].method, "GET");
            assert!(calls[0].body.is_none());
        }
    }
}

#[tokio::test]
async fn coding_of_nested_key_preserves_a_stopped_read() {
    let mut api = nested_key();
    let s = form_schema(&mut api);
    s["properties"]["from"] = json!({"type":"string"});
    s["patternProperties"] = json!({"^f(r?){50}":{"contentEncoding":"base64"}});
    let ctx = json!({"credentials":{"https://example.test":{"Second":"YWI="}}});
    let source = sdk::source_data(&api, None);
    let input = r#"{"header":{"Token":"ordinary"},"querystring":{"filter":{}}}"#;
    for context in [None, Some(&ctx)] {
        let mut options = openbindings_openapi::Options::default();
        options.limits.schema_fact_work = 1024;
        let seen = wire::Seen::default();
        let provider = OpenApi::new(options)
            .unwrap()
            .with_transport(wire::host(seen.clone()));
        let data = json!({"method":"get","path":"/sales"});
        let req = sdk::request(KIND_32, &source, &data, context);
        let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
        assert!(seen.borrow().is_empty());
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        let detail = sdk::openapi(&why);
        let r = detail.refusal().unwrap();
        assert_eq!(r.code(), "description-limit");
        assert_eq!(r.class(), Some(RefusalClass::NotSupported));
        assert_eq!(detail.limit(), Some("limits.schema_fact_work"));
        assert_eq!(r.remedy().kind(), "implementationLimit");
        assert_eq!(r.remedy().target(), "limits.schema_fact_work");
        assert!(r.message().unwrap().contains("maximum 1024"));
    }
}

/// OA32-026 excludes optional inspection through a dynamic reference.
/// The coding here is on the property itself, outside that reference.
async fn check_beside_dynamic_reference(direct: bool, with_reference: bool) {
    let mut api = nested_key();
    api["components"]["schemas"]["Inner"] = json!({"type":"string"});
    let field = &mut api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["schema"]["properties"]
        ["from"];
    *field = json!({"type":"string","contentEncoding":"base64"});
    if with_reference {
        field["$dynamicRef"] = json!("#/components/schemas/Inner");
    }
    let data = json!({"method":"get","path":"/sales"});
    let ctx = json!({"credentials":{"https://example.test":{"Second":"YWI="}}});
    let fields = if direct {
        json!({"from":"YWI="})
    } else {
        json!({})
    };
    let input = json!({"querystring":{"filter":fields},"header":{"Token":"ordinary"}});
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let source = sdk::source_data(&api, None);
    let req = sdk::request(KIND_32, &source, &data, (!direct).then_some(&ctx));
    let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
    let calls = seen.borrow();
    let refusal = why.as_ref().and_then(|d| sdk::openapi(d).refusal());
    println!(
        "dynamic reference={with_reference} direct={direct} terminal={:?} reason={:?} remedy={:?} requests={}",
        result.as_ref().err().map(|e| e.code()),
        refusal.map(|r| r.code()),
        refusal.map(|r| (r.remedy().kind(), r.remedy().target())),
        calls.len()
    );
    assert!(
        result.is_ok() && why.is_none(),
        "the property itself declares a coding"
    );
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "GET");
    assert_eq!(calls[0].target, "https://example.test/sales?from=YWI%3D");
    assert_eq!(calls[0].header("token"), Some("ordinary"));
    assert!(calls[0].body.is_none());
}

#[tokio::test]
async fn coding_beside_dynamic_reference_direct_control() {
    check_beside_dynamic_reference(true, false).await;
}

#[tokio::test]
async fn coding_beside_dynamic_reference_key_control() {
    check_beside_dynamic_reference(false, false).await;
}

#[tokio::test]
async fn coding_beside_dynamic_reference_direct() {
    check_beside_dynamic_reference(true, true).await;
}

#[tokio::test]
async fn coding_beside_dynamic_reference_key() {
    check_beside_dynamic_reference(false, true).await;
}

/// The reverse control. Only an excluded edge leads to a coding, even
/// when an ordinary reference sits beside it (OA32-020, OA32-026).
#[tokio::test]
async fn coding_beside_dynamic_reference_ignores_coding_only_behind_it() {
    for property in [
        json!({"type":"string","$dynamicRef":"#/components/schemas/Coded"}),
        json!({"$dynamicRef":"#/components/schemas/Coded","$ref":"#/components/schemas/Plain"}),
    ] {
        let mut api = nested_key();
        api["components"]["schemas"] = json!({
            "Plain":{"type":"string"},
            "Coded":{"type":"string","contentEncoding":"base64"}
        });
        form_schema(&mut api)["properties"]["from"] = property;
        check_nested_variant(&api, Some("YWI=")).await;
        let input = json!({"header":{"Token":"ordinary"},"querystring":{"filter":{"from":"YWI="}}});
        let data = json!({"method":"get","path":"/sales"});
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let source = sdk::source_data(&api, None);
        let req = sdk::request(KIND_32, &source, &data, None);
        let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
        assert!(seen.borrow().is_empty());
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        let r = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(r.code(), "body-unsendable");
        assert_eq!(r.remedy().kind(), "input");
        assert_eq!(r.remedy().target(), "/querystring/filter/from");
    }
}

/// OA32-014: choosing a representation for area does not choose one for from.
#[tokio::test]
async fn nested_query_parity_with_a_choice_for_another_member() {
    let mut api = nested_key();
    let form = &mut api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM];
    form["schema"]["properties"]["area"] = json!({"type":"string"});
    form["encoding"]["area"] = json!({"contentType":"text/plain, application/json"});
    let data =
        json!({"method":"get","path":"/sales","querystringPartMedia":{"area":"application/json"}});
    check_nested_suppliers(
        api,
        data,
        json!({"area":"west"}),
        "https://example.test/sales?area=%22west%22&from=YWI%3D",
    )
    .await;
}

/// OA31-098: the two names in one alternative supply one query field.
#[tokio::test]
async fn nested_query_parity_with_another_name_for_the_key() {
    let mut api = nested_key();
    api["components"]["securitySchemes"]["Third"] =
        api["components"]["securitySchemes"]["Second"].clone();
    api["security"][0]["Third"] = json!([]);
    check_nested_suppliers(
        api,
        json!({"method":"get","path":"/sales"}),
        json!({}),
        "https://example.test/sales?from=YWI%3D",
    )
    .await;
}

async fn check_nested_suppliers(mut api: Value, data: Value, fields: Value, target: &str) {
    let ctx = json!({"credentials":{"https://example.test":{"Second":"YWI="}}});
    for coded in [true, false] {
        let from = &mut form_schema(&mut api)["properties"]["from"];
        *from = json!({"type":"string"});
        if coded {
            from["contentEncoding"] = json!("base64");
        }
        let source = sdk::source_data(&api, None);
        for direct in [true, false] {
            let mut filter = fields.clone();
            if direct {
                filter["from"] = json!("YWI=");
            }
            let input = json!({"querystring":{"filter":filter},"header":{"Token":"ordinary"}});
            let req = sdk::request(KIND_32, &source, &data, (!direct).then_some(&ctx));
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
            let calls = seen.borrow();
            let refusal = why.as_ref().and_then(|d| sdk::openapi(d).refusal());
            println!(
                "nested target={target} coded={coded} direct={direct} terminal={:?} refusal={:?} requests={} actual={:?}",
                result.as_ref().err().map(|e| e.code()),
                refusal.map(|r| r.code()),
                calls.len(),
                calls
                    .first()
                    .map(|w| (w.method.as_str(), w.target.as_str()))
            );
            assert_eq!(calls.len(), usize::from(coded));
            if coded {
                assert!(result.is_ok() && why.is_none(), "{why:?}");
                assert_eq!(calls[0].method, "GET");
                assert_eq!(calls[0].target, target);
                assert_eq!(calls[0].header("token"), Some("ordinary"));
                assert!(calls[0].body.is_none());
            } else {
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                let refusal = refusal.unwrap();
                assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
                if !direct {
                    assert_eq!(refusal.code(), "credential-unsendable");
                    assert_eq!(refusal.remedy().kind(), "ruledLimit");
                    assert_eq!(refusal.remedy().target(), "OA32-030");
                    let message = refusal.message().unwrap();
                    assert!(!message.contains("YWI="));
                    if api["security"][0].get("Third").is_some() {
                        assert!(message.contains("from"));
                        assert!(!message.contains("Second") && !message.contains("Third"));
                    } else {
                        assert!(message.contains("Second"));
                    }
                }
            }
        }
    }
}

/// OA32-014, OA31-098: filling a shared query member later cannot
/// remove the binding's choices for the content inside that member.
#[tokio::test]
async fn nested_query_choices_still_apply_when_a_key_supplies_the_member() {
    let mut api = document_with(FORM);
    api["paths"]["/sales"]["get"]["parameters"][0]["required"] = json!(false);
    api["components"]["schemas"]["Filter"]["required"] = json!([]);
    api["components"]["securitySchemes"] =
        json!({"sample":{"type":"apiKey","in":"query","name":"from"}});
    api["security"] = json!([{"sample":[]}]);
    let context = json!({
        "security":["sample"],
        "credentials":{"https://example.test":{"sample":"YWI="}}
    });
    let data = json!({
        "method":"get","path":"/sales",
        "querystringPartMedia":{"from":{"arrayFormat":{"inner":"repeat"}}}
    });
    let empty = json!({});
    let missing = json!({"security":["sample"]});
    for property in [
        json!({"type":"string","contentEncoding":"base64"}),
        json!({"type":"string"}),
    ] {
        let coded = property.get("contentEncoding").is_some();
        api["components"]["schemas"]["Filter"]["properties"]["from"] = property;
        let source = sdk::source_data(&api, None);
        for (input, ctx, absent) in [
            (json!({}), Some(&context), true),
            (json!({"querystring":{"filter":{}}}), Some(&empty), false),
            (json!({"querystring":{"filter":{}}}), Some(&missing), false),
            (json!({"querystring":{"filter":{}}}), Some(&context), false),
            (
                json!({"querystring":{"filter":{"from":"YWI="}}}),
                None,
                false,
            ),
        ] {
            let req = sdk::request(KIND_32, &source, &data, ctx);
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
            let calls = seen.borrow();
            if absent {
                assert!(result.is_ok() && why.is_none());
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].method, "GET");
                assert_eq!(calls[0].target, "https://example.test/sales?from=YWI%3D");
                assert!(calls[0].body.is_none());
            } else {
                assert!(calls.is_empty(), "the writer ignored a nested choice");
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                let why = why.unwrap();
                let r = sdk::openapi(&why).refusal().unwrap();
                assert_eq!(r.code(), "body-unsendable");
                if ctx.is_none() && !coded {
                    assert_eq!(r.remedy().kind(), "input");
                    assert_eq!(r.remedy().target(), "/querystring/filter/from");
                } else {
                    assert_eq!(r.remedy().kind(), "implementation");
                    assert_eq!(r.remedy().target(), "nested form content");
                }
                assert!(!r.message().unwrap().contains("YWI="));
            }
        }
    }

    // The same binding still works when no one supplies the member.
    api["security"] = json!([{}, {"sample":[]}]);
    let source = sdk::source_data(&api, None);
    let input = r#"{"querystring":{"filter":{}}}"#;
    for elected in [false, true] {
        let anonymous = json!({"security":[]});
        let choice = if elected { &context } else { &anonymous };
        let req = sdk::request(KIND_32, &source, &data, Some(choice));
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
        let calls = seen.borrow();
        if elected {
            assert!(calls.is_empty());
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let r = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(r.remedy().target(), "nested form content");
        } else {
            assert!(result.is_ok() && why.is_none());
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].method, "GET");
            // The whole form is present and has no pairs.
            assert_eq!(calls[0].target, "https://example.test/sales?");
            assert!(calls[0].body.is_none());
        }
    }
}

/// A media type's parameters or position in a list do not turn a
/// string into a nested object or a sequence array (OA32-030, OA32-041).
#[tokio::test]
async fn a_query_key_observes_the_chosen_or_declared_field_shape() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    for media in [FORM, "application/jsonl", "text/event-stream"] {
        for (types, chosen) in [
            (media.to_string(), false),
            (format!("{media}; charset=utf-8"), false),
            (format!("application/octet-stream, {media}"), true),
            (format!("{media}, application/octet-stream"), true),
        ] {
            let mut data = json!({"method":"get","path":"/sales"});
            if chosen {
                data["querystringPartMedia"] = json!({"from":media});
            }
            let mut api = document_with(&types);
            api["paths"]["/sales"]["get"]["parameters"][0]["required"] = json!(false);
            api["components"]["schemas"]["Filter"]["required"] = json!([]);
            api["components"]["securitySchemes"] =
                json!({"sample":{"type":"apiKey","in":"query","name":"from"}});
            for optional in [false, true] {
                api["security"] = if optional {
                    json!([{"sample":[]},{}])
                } else {
                    json!([{"sample":[]}])
                };
                let source = sdk::source_data(&api, None);
                for ctx in [Some(&context), None] {
                    if optional && ctx.is_none() {
                        continue;
                    }
                    let req = sdk::request(KIND_32, &source, &data, ctx);
                    let seen = wire::Seen::default();
                    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                    let (result, why) =
                        sdk::diagnosed(&provider, req, &[r#"{"querystring":{"filter":{}}}"#]).await;
                    assert!(seen.borrow().is_empty(), "{types} {media}");
                    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED", "{types} {media}");
                    let why = why.unwrap();
                    let r = sdk::openapi(&why).refusal().unwrap();
                    let message = r.message().unwrap();
                    assert!(!message.contains("YWI="));
                    if r.code() == "credential-unsendable" {
                        assert!(message.contains(if media == FORM {
                            "OA32-030"
                        } else {
                            "OA32-041"
                        }));
                    } else {
                        // The client can reject an unrepresentable list before the key check.
                        assert_eq!(r.code(), "body-unsendable");
                        assert!(optional && chosen);
                    }
                }
            }
        }
    }
}

fn multipart_key(types: &str) -> Value {
    let mut api = document_with(types);
    api["paths"]["/sales"]["get"]["parameters"][0]["required"] = json!(false);
    api["components"]["schemas"]["Filter"]["required"] = json!([]);
    api["components"]["securitySchemes"] =
        json!({"sample":{"type":"apiKey","in":"query","name":"from"}});
    api["security"] = json!([{"sample":[]}]);
    api
}

async fn check_multipart_key(
    api: &Value,
    media: Option<&str>,
    input: &str,
    context: &Value,
    expected: Result<&str, (&str, &str)>,
) {
    let source = sdk::source_data(api, None);
    let mut data = json!({"method":"get","path":"/sales"});
    if let Some(media) = media {
        data["querystringPartMedia"] = json!({"from":media});
    }
    let req = sdk::request(KIND_32, &source, &data, Some(context));
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
    let calls = seen.borrow();
    match expected {
        Ok(target) => {
            assert!(result.is_ok() && why.is_none(), "{why:?}");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].method, "GET");
            assert_eq!(calls[0].target, target);
            assert!(calls[0].body.is_none());
        }
        Err((kind, target)) => {
            assert!(calls.is_empty(), "unexpected request for {media:?}");
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let r = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(r.code(), "body-unsendable");
            assert_eq!((r.remedy().kind(), r.remedy().target()), (kind, target));
            if kind == "implementation" && media.is_none() {
                assert_eq!(r.class(), Some(RefusalClass::NotSupported));
                assert!(r.message().unwrap().contains("need not choose"));
                assert!(!r.message().unwrap().contains("without an explicit choice"));
            }
            if target == "OA32-026" {
                assert_eq!(r.class(), Some(RefusalClass::Excluded));
            }
            assert!(!r.message().unwrap().contains("YWI="));
        }
    }
}

/// A query credential fills the same named member (OA32-014, OA31-098).
/// When a writer cannot use its chosen type, choosing it again cannot help.
#[tokio::test]
async fn an_elected_query_key_does_not_need_the_same_media_choice_again() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let empty = r#"{"querystring":{"filter":{}}}"#;
    let direct = r#"{"querystring":{"filter":{"from":"a +"}}}"#;
    for other in ["application/json", "multipart/form-data", "multipart/mixed"] {
        for types in [
            format!("text/plain, {other}"),
            format!("{other}, text/plain"),
        ] {
            let api = multipart_key(&types);
            let source = sdk::source_data(&api, None);
            for (media, encoded) in [("text/plain", "a+%2B"), ("application/json", "%22a+%2B%22")] {
                if media != "text/plain" && media != other {
                    continue;
                }
                let data =
                    json!({"method":"get","path":"/sales","querystringPartMedia":{"from":media}});
                let req = sdk::request(KIND_32, &source, &data, Some(&context));
                let seen = wire::Seen::default();
                let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                let (result, why) = sdk::diagnosed(&provider, req, &[empty]).await;
                assert!(seen.borrow().is_empty(), "{types} {media}");
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                let why = why.unwrap();
                let r = sdk::openapi(&why).refusal().unwrap();
                assert_eq!(r.code(), "body-unsendable");
                assert_eq!(r.class(), Some(RefusalClass::NotSupported), "{r}");
                assert_eq!(r.remedy().kind(), "implementation");
                assert_eq!(r.remedy().target(), "whole-query field encoding");
                let message = r.message().unwrap();
                assert!(message.contains("from") && message.contains("API key"));
                assert!(!message.contains("YWI="));
                assert!(!message.contains("querystringPartMedia must"));

                let target = format!("https://example.test/sales?from={encoded}");
                check_multipart_key(&api, Some(media), direct, &context, Ok(&target)).await;
                check_multipart_key(
                    &api,
                    Some(media),
                    "{}",
                    &context,
                    Ok("https://example.test/sales?from=YWI%3D"),
                )
                .await;
            }
            check_multipart_key(
                &api,
                None,
                empty,
                &context,
                Err(("bindingData", "/querystringPartMedia/from")),
            )
            .await;
        }
    }
}

#[tokio::test]
async fn equivalent_query_writers_do_not_require_a_binding_repair() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let empty = r#"{"querystring":{"filter":{}}}"#;
    let direct = r#"{"querystring":{"filter":{"from":"Y2Q="}}}"#;
    let limit = Err(("implementation", "whole-query field encoding"));
    for other in ["text/json", "text/plain", "image/png"] {
        for types in [
            format!("application/json, {other}"),
            format!("{other}, application/json"),
        ] {
            let mut api = multipart_key(&types);
            if other != "text/json" {
                let missing = Err(("bindingData", "/querystringPartMedia/from"));
                check_multipart_key(&api, None, direct, &context, missing).await;
                api["components"]["schemas"]["Filter"]["properties"]["from"]["contentEncoding"] =
                    json!("base64");
                check_multipart_key(
                    &api,
                    None,
                    empty,
                    &context,
                    Ok("https://example.test/sales?from=YWI%3D"),
                )
                .await;
            } else {
                check_multipart_key(&api, None, empty, &context, limit).await;
            }
            check_multipart_key(&api, None, direct, &context, limit).await;
        }
    }
}

/// A JSON and a form writer agree on the coded scalar alone. A field
/// admitting objects in an array cannot assume the scalar's encoding.
#[tokio::test]
async fn an_encoded_key_does_not_settle_nested_object_items() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let empty = r#"{"querystring":{"filter":{}}}"#;
    for pair in [
        format!("{FORM}, application/json"),
        format!("application/json, {FORM}"),
        format!("application/json, {FORM}, application/problem+json"),
        "application/json, application/json-seq".to_owned(),
        "application/jsonl, application/json-seq".to_owned(),
    ] {
        let mut api = multipart_key(&pair);
        api["components"]["schemas"]["Filter"]["properties"]["from"] = json!({"type":["string","array"],"contentEncoding":"base64","items":{"type":"object","properties":{"a":{"type":"string"}}}});
        if pair.contains("json-seq") {
            api["components"]["schemas"]["Filter"]["properties"]["from"]["items"] =
                json!({"type":"array","items":{"type":"string"}});
        }
        let source = sdk::source_data(&api, None);
        let data = json!({"method":"get","path":"/sales"});
        let req = sdk::request(KIND_32, &source, &data, Some(&context));
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let (result, why) = sdk::diagnosed(&provider, req, &[empty]).await;
        assert!(seen.borrow().is_empty());
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        let r = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(r.remedy().kind(), "implementation");
        assert!(r.class().is_none());
        assert!(!r.message().unwrap().contains("YWI="));
        assert!(!r.message().unwrap().contains("need not choose"));
    }
}

/// OA32-041. The value is an array of sequence items. An unsupported
/// writer cannot be repaired by changing a valid input.
#[tokio::test]
async fn unsupported_sequence_writing_is_not_an_input_error() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let mut api = multipart_key("application/jsonl, application/json-seq");
    api["components"]["schemas"]["Filter"]["properties"]["from"] = json!({"type":["string","array"],"contentEncoding":"base64","items":{"type":"array","items":{"type":"string"}}});
    for selected in ["application/jsonl", "application/json-seq"] {
        check_multipart_key(
            &api,
            Some(selected),
            r#"{"querystring":{"filter":{"from":[["x"]]}}}"#,
            &context,
            Err(("implementation", "a sequence of items in a named field")),
        )
        .await;
    }
}

/// OA31-078. An encoded scalar does not resolve a media range.
#[tokio::test]
async fn a_coded_scalar_does_not_choose_a_concrete_sequence_from_a_range() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    for types in [
        "application/*, application/jsonl",
        "application/jsonl, application/*",
    ] {
        let mut api = multipart_key(types);
        api["components"]["schemas"]["Filter"]["properties"]["from"]["contentEncoding"] =
            json!("base64");
        for input in [
            r#"{"querystring":{"filter":{"from":"YWI="}}}"#,
            r#"{"querystring":{"filter":{}}}"#,
        ] {
            check_multipart_key(
                &api,
                None,
                input,
                &context,
                Err(("bindingData", "/querystringPartMedia/from")),
            )
            .await;
        }
    }
}

/// A key is a string, but the binding must cover every admitted value
/// under OA31-078. The two alternatives disagree on uncoded items.
#[tokio::test]
async fn a_query_key_does_not_decide_the_encoding_of_array_items() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let empty = r#"{"querystring":{"filter":{}}}"#;
    let direct = r#"{"querystring":{"filter":{"from":"YWI="}}}"#;
    let array = r#"{"querystring":{"filter":{"from":["YWI="]}}}"#;
    let missing = Err(("bindingData", "/querystringPartMedia/from"));
    let limit = Err(("implementation", "whole-query field encoding"));
    for types in [
        "application/json, text/plain",
        "text/plain, application/json",
    ] {
        let mut api = multipart_key(types);
        api["components"]["schemas"]["Filter"]["properties"]["from"] =
            json!({"type":["string","array"],"contentEncoding":"base64","items":{"type":"string"}});
        for input in [empty, direct, array] {
            check_multipart_key(&api, None, input, &context, missing).await;
        }
        let witness = r#"{"querystring":{"filter":{"from":["x"]}}}"#;
        check_multipart_key(
            &api,
            Some("text/plain"),
            witness,
            &context,
            Ok("https://example.test/sales?from=x"),
        )
        .await;
        check_multipart_key(
            &api,
            Some("application/json"),
            witness,
            &context,
            Ok("https://example.test/sales?from=%22x%22"),
        )
        .await;
        api["components"]["schemas"]["Filter"]["properties"]["from"]["items"]["contentEncoding"] =
            json!("base64");
        check_multipart_key(
            &api,
            None,
            empty,
            &context,
            Ok("https://example.test/sales?from=YWI%3D"),
        )
        .await;
        for input in [direct, array] {
            check_multipart_key(&api, None, input, &context, limit).await;
        }
    }
}

/// The elected key supplies a string. A client that loses the selection
/// cannot require it again, even when the type has parameters or a suffix.
#[tokio::test]
async fn a_query_key_writer_can_lose_a_choice_before_checking_its_value() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    for (types, media, direct) in [
        (
            "text/plain, application/problem+json",
            "application/problem+json",
            Some("%22a+%2B%22"),
        ),
        (
            "text/plain; charset=utf-8, application/json",
            "text/plain; charset=utf-8",
            Some("a+%2B"),
        ),
        ("text/*", "text/csv", Some("a+%2B")),
        // The diagnostic says nothing about whether the key is canonical Base64.
        (
            "text/plain, application/octet-stream",
            "application/octet-stream",
            None,
        ),
    ] {
        let api = multipart_key(types);
        let source = sdk::source_data(&api, None);
        let data = json!({"method":"get","path":"/sales","querystringPartMedia":{"from":media}});
        let req = sdk::request(KIND_32, &source, &data, Some(&context));
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let (result, why) =
            sdk::diagnosed(&provider, req, &[r#"{"querystring":{"filter":{}}}"#]).await;
        assert!(seen.borrow().is_empty(), "{types} {media}");
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        let r = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(r.code(), "body-unsendable");
        assert_eq!(r.remedy().kind(), "implementation");
        assert_eq!(r.remedy().target(), "whole-query field encoding");
        let message = r.message().unwrap();
        assert!(message.contains("from") && message.contains("API key"));
        assert!(!message.contains("YWI="));
        assert!(!message.contains("querystringPartMedia must"));
        if let Some(encoded) = direct {
            assert_eq!(r.class(), Some(RefusalClass::NotSupported), "{r}");
            let target = format!("https://example.test/sales?from={encoded}");
            check_multipart_key(
                &api,
                Some(media),
                r#"{"querystring":{"filter":{"from":"a +"}}}"#,
                &context,
                Ok(&target),
            )
            .await;
        } else {
            assert_eq!(r.class(), None, "{r}");
            assert!(!message.contains("Use an implementation"));
        }
    }
}

#[tokio::test]
async fn the_elected_query_keys_choice_must_match_its_own_field() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let mut api = multipart_key("text/plain, application/json");
    api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["encoding"]["near"] =
        json!({"contentType":"text/plain, application/json"});
    let source = sdk::source_data(&api, None);
    for (parts, class, code) in [
        (
            json!({"near":"application/json"}),
            RefusalClass::CannotBeSent,
            "body-unsendable",
        ),
        (
            json!({"from":"image/png"}),
            RefusalClass::Unusable,
            "part-media-unmatched",
        ),
    ] {
        let data = json!({"method":"get","path":"/sales","querystringPartMedia":parts});
        let req = sdk::request(KIND_32, &source, &data, Some(&context));
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let (result, why) =
            sdk::diagnosed(&provider, req, &[r#"{"querystring":{"filter":{}}}"#]).await;
        assert!(seen.borrow().is_empty());
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        let r = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(r.code(), code);
        assert_eq!(r.class(), Some(class), "{r}");
        assert_eq!(r.remedy().kind(), "bindingData");
        assert_eq!(r.remedy().target(), "/querystringPartMedia/from");
        assert_eq!(
            r.message()
                .unwrap()
                .contains("This client cannot apply that choice"),
            code == "body-unsendable",
            "{r}"
        );
        assert!(!r.message().unwrap().contains("YWI="));
    }
}

/// An API key can be valid Base64 for one choice and still cannot supply a
/// multipart boundary in a URL field (OA32-014, OA32-030, OA31-098).
#[tokio::test]
async fn a_query_key_cannot_choose_octets_in_place_of_multipart() {
    const OCTET: &str = "application/octet-stream";
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let empty = r#"{"querystring":{"filter":{}}}"#;
    let direct = r#"{"querystring":{"filter":{"from":"YQ=="}}}"#;
    let key = Ok("https://example.test/sales?from=YWI%3D");
    let excluded = Err(("ruledLimit", "OA32-026"));
    for media in ["multipart/form-data", "multipart/mixed; boundary=x"] {
        for first in [true, false] {
            let types = if first {
                format!("{OCTET}, {media}")
            } else {
                format!("{media}, {OCTET}")
            };
            let mut api = multipart_key(&types);
            check_multipart_key(&api, Some(media), empty, &context, excluded).await;
            check_multipart_key(
                &api,
                None,
                empty,
                &context,
                Err(("bindingData", "/querystringPartMedia/from")),
            )
            .await;
            // The key is independent when the optional form is absent.
            check_multipart_key(&api, Some(media), "{}", &context, key).await;
            check_multipart_key(
                &api,
                Some(OCTET),
                direct,
                &context,
                Ok("https://example.test/sales?from=YQ%3D%3D"),
            )
            .await;
            if first {
                check_multipart_key(&api, Some(OCTET), empty, &context, key).await;
                // With alternatives the check follows actual election.
                api["security"] = json!([{}, {"sample":[]}]);
                check_multipart_key(&api, Some(media), empty, &context, excluded).await;
                let anonymous = json!({"security":[]});
                check_multipart_key(
                    &api,
                    Some(media),
                    empty,
                    &anonymous,
                    Ok("https://example.test/sales?"),
                )
                .await;
            }
        }
    }
}

/// Coding beside a dynamic reference lets the key supply text. A coding
/// reached only through that reference does not (OA32-020, OA31-085).
#[tokio::test]
async fn a_query_key_distinguishes_multipart_from_coded_text() {
    let context =
        json!({"security":["sample"],"credentials":{"https://example.test":{"sample":"YWI="}}});
    let mut api = multipart_key("multipart/form-data; boundary=x, application/octet-stream");
    let empty = r#"{"querystring":{"filter":{}}}"#;
    let choice = Some("multipart/form-data; boundary=x");
    api["components"]["schemas"]["Inner"] = json!({"type":"string","contentEncoding":"base64"});
    api["components"]["schemas"]["Filter"]["properties"]["from"] =
        json!({"type":"string","$dynamicRef":"#/components/schemas/Inner"});
    check_multipart_key(
        &api,
        choice,
        empty,
        &context,
        Err(("ruledLimit", "OA32-026")),
    )
    .await;
    api["components"]["schemas"]["Filter"]["properties"]["from"]["contentEncoding"] =
        json!("base64");
    // The writer still declines the fixed boundary, for its own reason.
    check_multipart_key(
        &api,
        choice,
        empty,
        &context,
        Err((
            "implementation",
            "multipart content that is encoded or lies in a form",
        )),
    )
    .await;
}

/// A null contributes no pair, but the following item still uses the
/// reference at index one (OA32-019, OA32-020, OA32-030).
#[tokio::test]
async fn a_query_item_after_null_uses_its_referenced_coding() {
    let context = json!({"security":["sample"],
        "credentials":{"https://example.test":{"sample":"YQ=="}}});
    let input = r#"{"querystring":{"filter":{"from":[null,"YWI="]}}}"#;
    let mut api = multipart_key(&format!("{FORM}, multipart/form-data"));
    api["components"]["schemas"]["Encoded"] =
        json!({"type":["string","null"],"contentEncoding":"base64"});
    api["components"]["schemas"]["Plain"] = json!({"type":["string","null"]});
    // An uncoded string cannot supply a nested URL form. The same text
    // with an applicable coding writes one value and supplies the key.
    for (second, other) in [("Encoded", "Plain"), ("Plain", "Encoded")] {
        let item = json!({"$ref":format!("#/components/schemas/{second}")});
        let fallback = json!({"$ref":format!("#/components/schemas/{other}")});
        let field = &mut api["components"]["schemas"]["Filter"]["properties"]["from"];
        *field = json!({"type":"array","prefixItems":[{"type":"null"},item],"items":fallback});
        let expected = if second == "Encoded" {
            Ok("https://example.test/sales?from=YWI%3D")
        } else {
            Err(("input", "/querystring/filter/from"))
        };
        check_multipart_key(&api, Some(FORM), input, &context, expected).await;
        // If every item is omitted, a late key is one string. Neither
        // the second item's coding nor the fallback applies to it.
        check_multipart_key(
            &api,
            Some("multipart/form-data"),
            r#"{"querystring":{"filter":{"from":[null,null]}}}"#,
            &context,
            Err(("ruledLimit", "OA32-026")),
        )
        .await;
    }
}

/// The same canonical Base64 does not establish its own coding. An
/// applicable contentEncoding makes it text in the URL field (OA31-085).
#[tokio::test]
async fn a_coded_query_key_can_send_text_with_a_multipart_choice() {
    let context = json!({"security":["sample"],
        "credentials":{"https://example.test":{"sample":"YWI="}}});
    let mut api = multipart_key("application/octet-stream, multipart/form-data");
    api["components"]["schemas"]["Filter"]["properties"]["from"] =
        json!({"$ref":"#/components/schemas/Field"});
    let input = r#"{"querystring":{"filter":{}}}"#;
    let media = Some("multipart/form-data");
    api["components"]["schemas"]["Field"] = json!({"type":"string"});
    check_multipart_key(
        &api,
        media,
        input,
        &context,
        Err(("ruledLimit", "OA32-026")),
    )
    .await;
    api["components"]["schemas"]["Field"]["contentEncoding"] = json!("base64");
    check_multipart_key(
        &api,
        media,
        input,
        &context,
        Ok("https://example.test/sales?from=YWI%3D"),
    )
    .await;
}

/// Asking for a credential cannot repair a prohibited member. Without
/// a configured alternative an anonymous call can omit it (OA31-057, OA31-100).
#[tokio::test]
async fn an_impossible_query_key_does_not_prompt_or_prevent_anonymous_access() {
    let data = json!({"method":"get","path":"/sales",
        "querystringPartMedia":{"from":"multipart/form-data"}});
    let input = r#"{"querystring":{"filter":{}}}"#;
    let mut api = multipart_key("application/octet-stream, multipart/form-data");
    for anonymous in [false, true] {
        if anonymous {
            api["security"] = json!([{"sample":[]},{}]);
        }
        let source = sdk::source_data(&api, None);
        let request = sdk::request(KIND_32, &source, &data, None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        // Before input the optional form could still be omitted.
        assert!(!matches!(
            sdk::checked_preflight(&provider, &request).unwrap(),
            openbindings_openapi::Preflight::Refused(_)
        ));
        assert!(seen.borrow().is_empty());
        let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
        let calls = seen.borrow();
        if anonymous {
            assert!(result.is_ok() && why.is_none(), "{why:?}");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].method, "GET");
            assert_eq!(calls[0].target, "https://example.test/sales?");
            assert!(calls[0].body.is_none());
        } else {
            assert!(calls.is_empty());
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let r = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(r.class(), Some(RefusalClass::Excluded));
            assert_eq!(r.remedy().target(), "OA32-026");
        }
    }
}

/// A common text writer neither makes every value an event stream nor
/// decides which representation the author meant (OA31-078, OA32-041).
#[tokio::test]
async fn an_unselected_event_stream_is_not_plain_text() {
    for types in [
        "text/plain, text/event-stream",
        "text/event-stream, text/plain",
    ] {
        for (schema, value, plain) in [
            (json!({"type":"integer"}), json!(7), "from=7"),
            (json!({"type":"boolean"}), json!(true), "from=true"),
            (json!({"type":"string"}), json!("x"), "from=x"),
            (
                json!({"type":"array","items":{"type":["null","integer"]}}),
                json!([null, 7, 8]),
                "from=7&from=8",
            ),
        ] {
            let mut api = document_with(types);
            api["components"]["schemas"]["Filter"]["properties"]["from"] = schema;
            let source = sdk::source_data(&api, None);
            let input = json!({"querystring":{"filter":{"from":value}}});
            for chosen in [false, true] {
                let mut data = json!({"method":"get","path":"/sales"});
                if chosen {
                    data["querystringPartMedia"] = json!({"from":"text/plain"});
                }
                let req = sdk::request(KIND_32, &source, &data, None);
                let seen = wire::Seen::default();
                let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
                let calls = seen.borrow();
                if chosen {
                    assert!(result.is_ok() && why.is_none());
                    assert_eq!(calls.len(), 1);
                    assert_eq!(
                        calls[0].target,
                        format!("https://example.test/sales?{plain}")
                    );
                } else {
                    assert!(calls.is_empty());
                    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                    let why = why.unwrap();
                    let r = sdk::openapi(&why).refusal().unwrap();
                    assert_eq!(r.remedy().kind(), "bindingData");
                    assert_eq!(r.remedy().target(), "/querystringPartMedia/from");
                }
            }
        }
    }
}

/// OA32-020, OA32-026 and OA31-085 apply beside a dynamic reference,
/// even when the selected media type has parameters or names a sequence.
#[tokio::test]
async fn sequence_types_keep_the_query_fields_own_coding() {
    for types in [
        "application/jsonl, application/x-ndjson",
        "application/x-ndjson, application/jsonl",
        "application/x-www-form-urlencoded; charset=utf-8",
    ] {
        let mut api = nested_key();
        api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["encoding"]["from"]["contentType"] =
            json!(types);
        let ctx = json!({"credentials":{"https://example.test":{"Second":"YWI="}}});
        for sibling in [false, true] {
            let mut field = json!({"type":"string","$dynamicRef":"#/components/schemas/Inner"});
            let mut inner = json!({"type":"string"});
            if sibling {
                field["contentEncoding"] = json!("base64");
            } else {
                inner["contentEncoding"] = json!("base64");
            }
            api["components"]["schemas"]["Inner"] = inner;
            form_schema(&mut api)["properties"]["from"] = field;
            let source = sdk::source_data(&api, None);
            let data = json!({"method":"get","path":"/sales"});
            for direct in [false, true] {
                let fields = if direct {
                    json!({"from":"YWI="})
                } else {
                    json!({})
                };
                let input = json!({"header":{"Token":"ordinary"},"querystring":{"filter":fields}});
                let req = sdk::request(KIND_32, &source, &data, (!direct).then_some(&ctx));
                let seen = wire::Seen::default();
                let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                let (result, why) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
                let calls = seen.borrow();
                if sibling {
                    assert!(result.is_ok() && why.is_none(), "{why:?}");
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0].target, "https://example.test/sales?from=YWI%3D");
                    assert_eq!(calls[0].header("token"), Some("ordinary"));
                    assert!(calls[0].body.is_none());
                } else {
                    assert!(calls.is_empty());
                    assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                }
            }
        }
    }
}

/// A null item contributes no pair. The next item keeps its original
/// position and its own coding (OA32-019, OA32-020, OA32-026).
#[tokio::test]
async fn a_query_items_own_coding_survives_an_omitted_pair() {
    let data = json!({"method":"get","path":"/sales"});
    for sibling in [false, true] {
        let mut api = document_with("application/jsonl, application/x-ndjson");
        let mut item = json!({"type":"string","$dynamicRef":"#/components/schemas/Inner"});
        let mut inner = json!({"type":"string"});
        if sibling {
            item["contentEncoding"] = json!("base64");
        } else {
            inner["contentEncoding"] = json!("base64");
        }
        api["components"]["schemas"]["Inner"] = inner;
        api["components"]["schemas"]["Filter"]["properties"]["from"] =
            json!({"type":"array","prefixItems":[{"type":"null"},item]});
        let source = sdk::source_data(&api, None);
        let req = sdk::request(KIND_32, &source, &data, None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let input = r#"{"querystring":{"filter":{"from":[null,"YWI="]}}}"#;
        let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
        let calls = seen.borrow();
        if sibling {
            assert!(result.is_ok() && why.is_none(), "{why:?}");
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].method, "GET");
            assert_eq!(calls[0].target, "https://example.test/sales?from=YWI%3D");
            assert!(calls[0].body.is_none());
        } else {
            assert!(calls.is_empty());
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        }
    }
}

/// An object can choose both the outer type and a type inside it.
/// An unsupported inner choice cannot be repaired by choosing again.
#[tokio::test]
async fn an_object_choice_selects_the_outer_query_type() {
    for types in [format!("{FORM}, text/plain"), format!("text/plain, {FORM}")] {
        let mut api = document_with(&types);
        let form = &mut api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM];
        form["encoding"]["from"]["encoding"] = json!({"a":{"contentType":"text/plain, text/csv"}});
        api["components"]["schemas"]["Filter"]["properties"]["from"] =
            json!({"type":"object","properties":{"a":{"type":"string"}}});
        let source = sdk::source_data(&api, None);
        let data = json!({"method":"get","path":"/sales","querystringPartMedia":{
            "from":{"media":FORM,"partMedia":{"a":"text/csv"}}
        }});
        let input = r#"{"querystring":{"filter":{"from":{"a":"x"}}}}"#;
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let req = sdk::request(KIND_32, &source, &data, None);
        let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
        assert!(seen.borrow().is_empty());
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let why = why.unwrap();
        let r = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(r.remedy().kind(), "implementation", "{r:?}");
        assert_eq!(r.remedy().target(), "nested form content");
    }
}

fn query_alternatives(mut security: Value, reverse: bool) -> Value {
    let mut api = document_with("application/jsonl");
    api["paths"]["/sales"]["get"]["parameters"][0]["required"] = json!(false);
    api["components"]["schemas"]["Filter"]["required"] = json!([]);
    api["components"]["securitySchemes"] = json!({
        "A":{"type":"apiKey","in":"query","name":"from"},
        "B":{"type":"apiKey","in":"query","name":"from"},
        "C":{"type":"apiKey","in":"query","name":"other"}
    });
    if reverse {
        security.as_array_mut().unwrap().reverse();
    }
    api["security"] = security;
    api
}

fn distinct_multipart_keys(reverse: bool) -> (Value, Value) {
    let mut api = query_alternatives(json!([{"A":[]},{"C":[]}]), reverse);
    api["components"]["schemas"]["Filter"]["properties"]["other"] = json!({"type":"string"});
    api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["encoding"] = json!({
        "from":{"contentType":"application/octet-stream, multipart/form-data"},
        "other":{"contentType":"application/octet-stream, multipart/mixed"}
    });
    let data = json!({"method":"get","path":"/sales","querystringPartMedia":{
        "from":"multipart/form-data","other":"multipart/mixed"
    }});
    (api, data)
}

/// OA31-057. Each alternative requires a different omitted member.
#[tokio::test]
async fn missing_query_choices_can_rule_out_every_login() {
    use openbindings_openapi::Preflight;
    for reverse in [false, true] {
        for other in [
            "multipart/mixed",
            "application/*",
            "application/json, text/plain",
            "text/plain",
        ] {
            let (mut api, _) = distinct_multipart_keys(reverse);
            api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["encoding"] = json!({
                "from":{"contentType":"application/*"}, "other":{"contentType":other}
            });
            let source = sdk::source_data(&api, None);
            let data = json!({"method":"get","path":"/sales","input":{"querystring":{"filter":{"const":{}}}}});
            let req = sdk::request(KIND_32, &source, &data, None);
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let pre = sdk::checked_preflight(&provider, &req).unwrap();
            match &pre {
                Preflight::Refused(r) if other != "text/plain" => {
                    assert_eq!(r.class(), Some(RefusalClass::CannotBeSent));
                    assert_eq!(r.remedy().kind(), "bindingData");
                    assert_eq!(r.remedy().target(), "/querystringPartMedia/from");
                }
                Preflight::Challenge(_) if other == "text/plain" => {}
                _ => panic!("other={other}, got {pre:?}"),
            }
            assert!(seen.borrow().is_empty());
        }
    }
}

/// The first missing choice belongs to an alternative that cannot
/// supply its other field. Only the second alternative can be repaired.
#[tokio::test]
async fn a_query_choice_on_an_excluded_alternative_is_not_a_repair() {
    use openbindings_openapi::Preflight;
    for reverse in [false, true] {
        let mut api = query_alternatives(json!([{"A":[],"Z":[]},{"C":[]}]), reverse);
        api["components"]["securitySchemes"]["Z"] =
            json!({"type":"apiKey","in":"query","name":"z"});
        for name in ["other", "z"] {
            api["components"]["schemas"]["Filter"]["properties"][name] = json!({"type":"string"});
        }
        api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM]["encoding"] = json!({
            "from":{"contentType":"application/*"}, "other":{"contentType":"application/*"}, "z":{"contentType":"multipart/mixed"}
        });
        let source = sdk::source_data(&api, None);
        let data =
            json!({"method":"get","path":"/sales","input":{"querystring":{"filter":{"const":{}}}}});
        let req = sdk::request(KIND_32, &source, &data, None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let Preflight::Refused(r) = sdk::checked_preflight(&provider, &req).unwrap() else {
            panic!("expected a refusal before challenge");
        };
        assert_eq!(r.remedy().target(), "/querystringPartMedia/other");
        assert!(seen.borrow().is_empty());
    }
}

/// OA31-057, OA32-026. Each answer would need a boundary in a URL field,
/// even though the two logins would put it in different fields.
#[tokio::test]
async fn different_multipart_fields_can_rule_out_every_login() {
    use openbindings_openapi::Preflight;
    for reverse in [false, true] {
        let (api, mut data) = distinct_multipart_keys(reverse);
        let source = sdk::source_data(&api, None);
        for fixed in [false, true] {
            let input = if fixed {
                data["input"] = json!({"querystring":{"filter":{"const":{}}}});
                "{}"
            } else {
                r#"{"querystring":{"filter":{}}}"#
            };
            let req = sdk::request(KIND_32, &source, &data, None);
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let pre = sdk::checked_preflight(&provider, &req).unwrap();
            match &pre {
                Preflight::Refused(r) if fixed => {
                    assert_eq!(r.class(), Some(RefusalClass::Excluded));
                    assert_eq!(r.remedy().target(), "OA32-026");
                }
                Preflight::Challenge(_) if !fixed => {}
                _ => panic!("fixed={fixed}, got {pre:?}"),
            }
            assert!(seen.borrow().is_empty());
            let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
            assert!(seen.borrow().is_empty());
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            let why = why.unwrap();
            let r = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(r.code(), "body-unsendable");
            assert_eq!(r.class(), Some(RefusalClass::Excluded));
            assert_eq!(r.remedy().kind(), "ruledLimit");
            assert_eq!(r.remedy().target(), "OA32-026");
        }
    }
}

/// An omitted form, a different media choice or an uncertain coding
/// leaves the choice of login to the caller (OA31-085, OA31-100).
#[tokio::test]
async fn a_possible_query_key_keeps_the_challenge_open() {
    let empty = r#"{"querystring":{"filter":{}}}"#;
    let chosen = json!({"security":["C"],"credentials":{"https://example.test":{"C":"YWI="}}});
    for reverse in [false, true] {
        for case in ["omitted", "octets", "coded", "limited", "both-on-A"] {
            let (mut api, mut data) = distinct_multipart_keys(reverse);
            let schema = &mut api["components"]["schemas"]["Filter"];
            let mut options = openbindings_openapi::Options::default();
            match case {
                "octets" => {
                    data["querystringPartMedia"]["other"] = json!("application/octet-stream")
                }
                "coded" => schema["properties"]["other"]["contentEncoding"] = json!("base64"),
                "limited" => {
                    schema["patternProperties"] =
                        json!({"^f(r?){50}$":{"contentEncoding":"base64"}});
                    options.limits.schema_fact_work = 1024;
                }
                "both-on-A" => {
                    // Two impossible fields on one login cannot rule out two logins.
                    api["components"]["securitySchemes"]["B"]["name"] = json!("other");
                    api["components"]["securitySchemes"]["C"] =
                        json!({"type":"apiKey","in":"header","name":"X-Alt"});
                    api["security"][usize::from(reverse)] = json!({"A":[],"B":[]});
                }
                _ => {}
            }
            let input = if case == "omitted" { "{}" } else { empty };
            let source = sdk::source_data(&api, None);
            let seen = wire::Seen::default();
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(wire::host(seen.clone()));
            let req = sdk::request(KIND_32, &source, &data, None);
            let (result, _) = sdk::diagnosed(&provider, req, &[input]).await;
            assert!(seen.borrow().is_empty());
            let choices = sdk::alternatives(&sdk::challenge(&result.unwrap_err()));
            assert!(choices.iter().any(|a| sdk::credentials(a) == ["C"]));
            if case == "limited" {
                // The same read is compulsory after an explicit choice.
                let elect = json!({"security":["A"]});
                let req = sdk::request(KIND_32, &source, &data, Some(&elect));
                let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                assert!(seen.borrow().is_empty());
                let why = why.unwrap();
                assert_eq!(sdk::openapi(&why).limit(), Some("limits.schema_fact_work"));
            }
            if matches!(case, "omitted" | "octets") {
                let req = sdk::request(KIND_32, &source, &data, Some(&chosen));
                let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
                assert!(result.is_ok() && why.is_none(), "{case}: {why:?}");
                let calls = seen.borrow();
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].method, "GET");
                assert_eq!(calls[0].target, "https://example.test/sales?other=YWI%3D");
                assert!(calls[0].body.is_none());
            }
        }
    }
}

/// Count alternatives that need the field, not names in an alias group (OA31-057, OA31-098).
#[tokio::test]
async fn a_query_key_that_cannot_supply_a_sequence_is_not_requested() {
    use openbindings_openapi::Preflight;
    let choose_a = json!({"security":["A"]});
    let choose_c = json!({"security":["C"],"credentials":{"https://example.test":{"C":"ok"}}});
    for reverse in [false, true] {
        let aliases = json!([{"A":[],"B":[]},{"C":[]}]);
        for (security, context, outcome) in [
            (json!([{"A":[],"B":[]},{"A":[]}]), None, "refuse"),
            (json!([{"A":[]},{"C":[]}]), Some(&choose_a), "refuse"),
            (aliases.clone(), None, "ask"),
            (aliases, Some(&choose_c), "send"),
        ] {
            let source = sdk::source_data(&query_alternatives(security, reverse), None);
            for fixed in [false, true] {
                let mut data = json!({"method":"get","path":"/sales"});
                let input = if fixed {
                    data["input"] = json!({"querystring":{"filter":{"const":{}}}});
                    "{}"
                } else {
                    r#"{"querystring":{"filter":{}}}"#
                };
                let req = sdk::request(KIND_32, &source, &data, context);
                let seen = wire::Seen::default();
                let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                let pre = sdk::checked_preflight(&provider, &req).unwrap();
                assert!(seen.borrow().is_empty());
                match (&pre, outcome) {
                    (Preflight::Refused(r), "refuse") if fixed => {
                        assert_eq!(r.code(), "credential-unsendable");
                        assert_eq!(r.remedy().target(), "OA32-041");
                    }
                    (Preflight::Challenge(_), "refuse") if !fixed => {}
                    (Preflight::Challenge(_), "ask") | (Preflight::Ready, "send") => {}
                    _ => panic!("fixed={fixed}, expected {outcome}, got {pre:?}"),
                }
                let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
                let calls = seen.borrow();
                if outcome == "send" {
                    assert!(result.is_ok() && why.is_none());
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0].method, "GET");
                    assert_eq!(calls[0].target, "https://example.test/sales?other=ok");
                    assert!(calls[0].body.is_none());
                } else {
                    assert!(calls.is_empty());
                    let error = result.unwrap_err();
                    if outcome == "ask" {
                        let choices = sdk::alternatives(&sdk::challenge(&error));
                        assert!(choices.iter().any(|a| sdk::credentials(a) == ["C"]));
                    } else {
                        assert_eq!(error.code(), "ERR_REFUSED");
                        let why = why.unwrap();
                        let r = sdk::openapi(&why).refusal().unwrap();
                        assert_eq!(r.code(), "credential-unsendable");
                        assert_eq!(r.class(), Some(RefusalClass::CannotBeSent));
                        assert_eq!(r.remedy().target(), "OA32-041");
                    }
                }
            }
        }
    }
}

/// A direct header can win step 2 before a held key wins step 3 (OA31-100, OA32-023).
#[tokio::test]
async fn a_fixed_query_does_not_fix_the_login_before_input() {
    use openbindings_openapi::Preflight;
    let data = json!({"method":"get","path":"/sales","input":{
        "querystring":{"filter":{"const":{}}},"header":{"X-Alt":"x"}
    }});
    let context = json!({"credentials":{"https://example.test":{"A":"held"}}});
    for reverse in [false, true] {
        let mut api = query_alternatives(json!([{"A":[]},{"C":[]}]), reverse);
        api["components"]["securitySchemes"]["C"] =
            json!({"type":"apiKey","in":"header","name":"X-Alt","deprecated":true});
        let params = &mut api["paths"]["/sales"]["get"]["parameters"];
        params.as_array_mut().unwrap().push(json!({
            "in":"header","name":"X-Alt","schema":{"type":"string"}
        }));
        let source = sdk::source_data(&api, None);
        for (input, sends) in [("{}", false), (r#"{"x":"ok"}"#, true)] {
            let req = sdk::request(KIND_32, &source, &data, Some(&context));
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let pre = sdk::checked_preflight(&provider, &req).unwrap();
            assert!(!matches!(pre, Preflight::Refused(_)), "{pre:?}");
            assert!(seen.borrow().is_empty());
            let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
            let calls = seen.borrow();
            if sends {
                assert!(result.is_ok() && why.is_none());
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].method, "GET");
                assert_eq!(calls[0].target, "https://example.test/sales?");
                assert_eq!(calls[0].header("x-alt"), Some("ok"));
                assert!(calls[0].header("authorization").is_none());
                assert!(calls[0].body.is_none());
            } else {
                assert!(calls.is_empty());
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                let why = why.unwrap();
                let r = sdk::openapi(&why).refusal().unwrap();
                assert_eq!(r.code(), "credential-unsendable");
                assert_eq!(r.remedy().target(), "OA32-041");
            }
        }
    }
}

/// Only a compulsory field warrants looking up its coding before a question.
/// A stopped read cannot establish that the field is uncoded (OA32-026).
#[tokio::test]
async fn a_shared_query_field_respects_the_schema_work_limit() {
    for reverse in [false, true] {
        for (security, compulsory) in [
            (json!([{"A":[]},{"B":[]}]), true),
            (json!([{"A":[],"B":[]},{"C":[]}]), false),
        ] {
            let mut api = query_alternatives(security, reverse);
            api["components"]["schemas"]["Filter"]["patternProperties"] =
                json!({"^f(r?){50}":{"contentEncoding":"base64"}});
            let source = sdk::source_data(&api, None);
            let mut options = openbindings_openapi::Options::default();
            options.limits.schema_fact_work = 1024;
            let seen = wire::Seen::default();
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(wire::host(seen.clone()));
            let data = json!({"method":"get","path":"/sales"});
            let req = sdk::request(KIND_32, &source, &data, None);
            let (result, why) =
                sdk::diagnosed(&provider, req, &[r#"{"querystring":{"filter":{}}}"#]).await;
            assert!(seen.borrow().is_empty());
            let error = result.unwrap_err();
            if compulsory {
                assert_eq!(error.code(), "ERR_REFUSED");
                let why = why.unwrap();
                let detail = sdk::openapi(&why);
                let refusal = detail.refusal().unwrap();
                assert_eq!(refusal.code(), "description-limit");
                assert_eq!(refusal.class(), Some(RefusalClass::NotSupported));
                assert_eq!(detail.limit(), Some("limits.schema_fact_work"));
                assert_eq!(refusal.remedy().kind(), "implementationLimit");
                assert_eq!(refusal.remedy().target(), "limits.schema_fact_work");
            } else {
                let choices = sdk::alternatives(&sdk::challenge(&error));
                assert!(choices.iter().any(|a| sdk::credentials(a) == ["C"]));
            }
        }
    }
}

/// A key can supply Base64 text (OA31-085), never an uncoded sequence (OA32-041).
#[tokio::test]
async fn changing_the_query_key_can_only_repair_the_octet_field() {
    let data = json!({"method":"get","path":"/sales"});
    let input = r#"{"querystring":{"filter":{}}}"#;
    for media in ["application/jsonl", "application/octet-stream"] {
        let mut api = query_alternatives(json!([{"A":[]},{"C":[]}]), false);
        let form = &mut api["paths"]["/sales"]["get"]["parameters"][0]["content"][FORM];
        form["encoding"]["from"]["contentType"] = json!(media);
        let source = sdk::source_data(&api, None);
        for key in ["YQ..", "YQ=="] {
            let context =
                json!({"security":["A"],"credentials":{"https://example.test":{"A":key}}});
            let req = sdk::request(KIND_32, &source, &data, Some(&context));
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let (result, why) = sdk::diagnosed(&provider, req, &[input]).await;
            let calls = seen.borrow();
            if media == "application/octet-stream" && key == "YQ==" {
                assert!(result.is_ok() && why.is_none());
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].method, "GET");
                assert_eq!(calls[0].target, "https://example.test/sales?from=YQ%3D%3D");
                assert!(calls[0].body.is_none());
                assert!(calls[0].header("authorization").is_none());
                continue;
            }
            assert!(calls.is_empty());
            let error = result.unwrap_err();
            assert_eq!(error.code(), "ERR_REFUSED");
            assert!(error.data().is_none());
            let why = why.unwrap();
            let r = sdk::openapi(&why).refusal().unwrap();
            assert_eq!(r.class(), Some(RefusalClass::CannotBeSent));
            let message = r.message().unwrap();
            assert!(!message.contains(key) && !message.contains("YQ%3D%3D"));
            if media == "application/jsonl" {
                assert_eq!(r.code(), "credential-unsendable");
                assert_eq!(r.remedy().kind(), "ruledLimit");
                assert_eq!(r.remedy().target(), "OA32-041");
                assert!(message.contains("from") && message.contains("array"));
            } else {
                assert_eq!(r.code(), "body-unsendable");
                assert_eq!(r.remedy().kind(), "context");
                assert_eq!(r.remedy().target(), "/credentials");
            }
        }
    }
}

/// A caller can supply exactly the required text and still need the binding author's help.
/// The place of the refused value and the choices open to the caller are separate facts.
#[tokio::test]
async fn a_whole_query_refusal_leaves_the_authors_encoding_choice_visible() {
    let plain = OpenApi::default();
    let mut reasons = Vec::new();
    for (schema, input, expected) in [
        (json!({"type":"string", "const":"a b"}), "a b", "a%20b"),
        (json!({"type":"string", "enum":["a#b"]}), "a#b", "a%23b"),
        (json!({"type":"string", "const":"a%"}), "a%", "a%25"),
    ] {
        let mut api = whole("text/plain");
        let p = &mut api["paths"]["/items"]["get"]["parameters"][0];
        p["required"] = json!(true);
        p["content"]["text/plain"]["schema"] = schema;
        let source = sdk::source_data(&api, None);
        let run = sdk::pull_new(&plain, KIND_32, &source).await.ok().unwrap();
        let held: Value = serde_json_compat::from_str(&run.text()).unwrap();
        let binding = &held["bindings"]["items.api"]["data"];
        let given = json!({"q": input});
        let query = format!("https://example.test/items?{expected}");
        assert_eq!(
            whole_call(KIND_32, &api, binding, &given).await,
            Ok(query.clone())
        );
        let mut encoded = binding.clone();
        encoded["querystringEncoded"] = json!(true);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let request = sdk::request(KIND_32, &source, &encoded, None);
        let (result, why) = sdk::diagnosed(&provider, request, &[&given.to_string()]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        assert!(seen.borrow().is_empty());
        let why = why.unwrap();
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.code(), "parameter-value-unsendable");
        assert_eq!(refusal.remedy().kind(), "input");
        assert_eq!(refusal.remedy().target(), "/q");
        reasons.push(refusal.to_string());

        // A different source permitting encoded text still has a working choice.
        let mut allowed = api.clone();
        allowed["paths"]["/items"]["get"]["parameters"][0]["content"]["text/plain"]["schema"] =
            json!({"type":"string"});
        assert_eq!(
            whole_call(KIND_32, &allowed, &encoded, &json!({"q":expected})).await,
            Ok(query)
        );
    }
    for reason in reasons {
        assert!(reason.contains("querystringEncoded"), "{reason}");
        // Experimental recovery condition only. Do not advise violating the input schema.
        assert!(
            reason.contains("operation")
                && reason.contains("binding")
                && !reason.ends_with(r#"Correct the invocation input at "/q"."#),
            "{reason}"
        );
    }
}

#[tokio::test]
async fn an_encoded_query_keeps_the_refused_values_origin() {
    // Original message byte lengths without the input pointer.
    encoded_origin("private text", 239).await;
    encoded_origin("private%", 232).await;
}

async fn encoded_origin(invalid: &str, ceiling: usize) {
    const ENCODED_QUERY_EXPLANATION: &str =
        "the binding's querystringEncoded says that it is already encoded";
    let api = whole("text/plain");
    let source = sdk::source_data(&api, None);
    let native = json!({"querystring":{"q":invalid}});
    let mapped = json!({"querystring":{"q":"a/b~c"}});
    let member = json!({"a/b~c":invalid});
    let constant = json!({"querystring":{"q":{"const":invalid}}});
    let expression = json!("{'querystring': {'q': word}}");
    for (map, given, kind, pointer) in [
        (None, native, "input", "/querystring/q"),
        (Some(mapped), member, "input", "/a~1b~0c"),
        (
            Some(constant),
            json!({}),
            "bindingData",
            "/input/querystring/q/const",
        ),
        (
            Some(expression),
            json!({"word":invalid}),
            "bindingData",
            "/input",
        ),
    ] {
        let mut data = json!({"path":"/items","method":"get","querystringEncoded":true});
        if let Some(map) = map {
            data["input"] = map;
        }
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let request = sdk::request(KIND_32, &source, &data, None);
        let (result, why) = sdk::diagnosed(&provider, request, &[&given.to_string()]).await;
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        assert!(seen.borrow().is_empty());
        let why = why.unwrap();
        let refusal = sdk::openapi(&why).refusal().unwrap();
        assert_eq!(refusal.code(), "parameter-value-unsendable");
        assert_eq!(refusal.class(), Some(RefusalClass::CannotBeSent));
        assert_eq!(refusal.remedy().kind(), kind);
        assert_eq!(refusal.remedy().target(), pointer);
        let message = refusal.message().unwrap();
        assert!(message.contains(ENCODED_QUERY_EXPLANATION), "{message}");
        assert!(!message.contains(invalid), "{message}");
        assert!(message.contains(pointer), "{message}");
        if kind == "input" {
            assert!(message.len() <= ceiling + pointer.len(), "{message}");
            assert!(message.contains("review the binding"), "{message}");
        } else {
            assert!(!message.contains("review the binding"), "{message}");
            if pointer == "/input" {
                assert!(message.contains("Correct the expression"), "{message}");
            } else {
                assert!(message.contains("Correct binding data"), "{message}");
            }
        }
    }
}
