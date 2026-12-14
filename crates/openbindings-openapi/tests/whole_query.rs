//! OA32-014: the operation input and the named form fields describe the same value.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_32, OpenApi};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";

fn document() -> Value {
    json!({
        "openapi": "3.2.1",
        "info": {"title":"Reports","version":"1"},
        "servers": [{"url":"https://example.test"}],
        "paths": {"/sales":{"get":{
            "operationId":"sales",
            "parameters":[{"in":"querystring","name":"filter","required":true,
                "content":{(FORM):{"schema":{"$ref":"#/components/schemas/Filter"},
                    "encoding":{"from":{"contentType":"text/plain, application/json"}}}}}],
            "responses":{"204":{"description":"Empty"}}
        }}},
        "components":{"schemas":{"Filter":{
            "type":"object","required":["from"],"additionalProperties":false,
            "properties":{"from":{"type":"string"},"near":{"type":"object"}}
        }}}
    })
}

#[tokio::test]
async fn pull_relocates_form_schema_and_preserves_authored_choice() {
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
    let choice = &mut obi["bindings"]["sales.api"]["data"]["partMedia"]["from"];
    assert_eq!(choice, "text/plain");
    *choice = json!("application/json");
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
async fn query_fields_are_canonical_and_media_is_checked_even_for_absent_members() {
    let source = wire::source(KIND_32, &document(), None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let input = r#"{"querystring":{"filter":{"near":{"z": 1.50,"a":1e2},"from":"\u0061 +"}}}"#;
    let mut data = json!({"path":"/sales","method":"get"});
    assert!(
        wire::call_bound(&provider, &source, &data, &[input], None)
            .await
            .is_err()
    );
    data["partMedia"] = json!({"from":"image/png"});
    for value in [input, r#"{"querystring":{"filter":{}}}"#] {
        assert!(
            wire::call_bound(&provider, &source, &data, &[value], None)
                .await
                .is_err()
        );
    }
    assert!(seen.borrow().is_empty());
    for (media, value) in [("text/plain", "a+%2B"), ("application/json", "%22a+%2B%22")] {
        data["partMedia"]["from"] = json!(media);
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
        let data = json!({"path":"/sales","method":"get","partMedia":{"from":"text/plain"}});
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
    assert_eq!(
        data["partMedia"],
        json!({"from":"text/plain","tag":"application/json"})
    );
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
    for field in ["itemEncoding", "itemSchema"] {
        let mut conflict = api.clone();
        conflict["components"]["mediaTypes"]["Search"][field] = json!({});
        let source = wire::source(KIND_32, &conflict, None);
        let input = r#"{"querystring":{"filter":{"from":"x"}}}"#;
        let data = json!({"path":"/sales","method":"get","partMedia":{"from":"text/plain"}});
        assert!(
            wire::call_bound(&provider, &source, &data, &[input], None)
                .await
                .is_err()
        );
        assert!(seen.borrow().is_empty());
    }
}

#[tokio::test]
async fn a_shared_part_name_never_produces_duplicate_choices() {
    let mut api = document();
    let mut post = api["paths"]["/sales"]["get"].take();
    post["requestBody"] = json!({"required":true,"content":{(FORM):{
        "schema":{"type":"object","required":["from"],"properties":{"from":{"type":"string"}}},
        "encoding":{"from":{"contentType":"application/json, text/plain"}}
    }}});
    api["paths"]["/sales"] = json!({"post":post});
    let provider = OpenApi::default();
    let result =
        sdk::result_json(&sdk::pulled(&provider, KIND_32, &sdk::source_data(&api, None)).await);
    assert_eq!(
        result["additions"]["bindings"]["sales.api"]["data"]["partMedia"],
        json!({"from":"application/json"})
    );
    api["paths"]["/sales"]["post"]["requestBody"]["content"][FORM]["encoding"]["from"]["contentType"] =
        json!("text/csv, application/problem+json");
    let result =
        sdk::result_json(&sdk::pulled(&provider, KIND_32, &sdk::source_data(&api, None)).await);
    assert!(
        result["additions"]["bindings"]["sales.api"].is_null(),
        "{result}"
    );
    assert!(
        result["report"].to_string().contains("distinct names"),
        "{result}"
    );
}

#[tokio::test]
async fn a_kept_choice_must_match_both_forms_after_either_encoding_changes() {
    let mut api = document();
    let mut post = api["paths"]["/sales"]["get"].take();
    post["requestBody"] = json!({"required":true, "content":post["parameters"][0]["content"]});
    api["paths"]["/sales"] = json!({"post":post});
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let initial = sdk::pull_new(&provider, KIND_32, &sdk::source_data(&api, None))
        .await
        .ok()
        .unwrap();
    for change_query in [true, false] {
        let mut obi: Value = serde_json_compat::from_str(&initial.text()).unwrap();
        let operation = &mut obi["sources"]["api"]["data"]["document"]["paths"]["/sales"]["post"];
        let changed = if change_query {
            &mut operation["parameters"][0]
        } else {
            &mut operation["requestBody"]
        };
        changed["content"][FORM]["encoding"]["from"]["contentType"] =
            json!("application/json, text/csv");
        let source = wire::source(KIND_32, &obi["sources"]["api"]["data"]["document"], None);
        let data = &obi["bindings"]["sales.api"]["data"];
        assert_eq!(data["partMedia"]["from"], "text/plain");
        let input = r#"{"filter":{"from":"x"},"payload":{"from":"y"}}"#;
        assert!(
            wire::call_bound(&provider, &source, data, &[input], None)
                .await
                .is_err()
        );
        assert!(seen.borrow().is_empty());
        let check = sdk::pull_document(&provider, sdk::conformant(&obi.to_string()), sdk::SOURCE)
            .await
            .ok()
            .unwrap();
        let verdict = sdk::result_json(&check.result);
        assert!(
            !verdict.to_string().contains("can also choose from"),
            "{verdict}"
        );
        let row = verdict["report"]["existing"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["status"] == "stale")
            .unwrap_or_else(|| panic!("{verdict}"));
        assert_eq!(
            row["proposal"]["data"]["partMedia"]["from"], "application/json",
            "{row}"
        );
        obi["bindings"]["sales.api"]["data"]["partMedia"]["from"] = json!("application/json");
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
                .all(|r| r["status"] == "current"),
            "{verdict}"
        );
        wire::call_bound(
            &provider,
            &source,
            &obi["bindings"]["sales.api"]["data"],
            &[input],
            None,
        )
        .await
        .unwrap();
        let got = seen.borrow_mut().pop().unwrap();
        assert_eq!(got.target, "https://example.test/sales?from=%22x%22");
        assert_eq!(got.body.as_deref(), Some("from=%22y%22"));
    }
}

#[tokio::test]
async fn a_media_choice_does_not_turn_a_null_query_member_into_text() {
    let mut api = document();
    api["components"]["schemas"]["Filter"]["properties"]["from"] = json!({});
    let source = wire::source(KIND_32, &api, None);
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let data = json!({"path":"/sales","method":"get","partMedia":{"from":"application/json"}});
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
async fn one_media_map_only_controls_forms_that_declare_the_choice() {
    for shared in [false, true] {
        let mut api = document();
        let mut post = api["paths"]["/sales"]["get"].take();
        post["parameters"][0]["required"] = json!(false);
        post["parameters"][0]["content"][FORM]["encoding"]["from"]["contentType"] =
            json!("application/json, text/csv");
        post["requestBody"] = json!({"required":true,"content":{(FORM):{
            "schema":{"type":"object","properties":{"from":{"type":"string"}}}
        }}});
        if shared {
            post["requestBody"]["content"][FORM]["encoding"] =
                json!({"from":{"contentType":"text/plain, application/json"}});
        }
        api["paths"]["/sales"] = json!({"post":post});
        let source = wire::source(KIND_32, &api, None);
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let mut data =
            json!({"path":"/sales","method":"post","partMedia":{"from":"application/json"}});
        let both = r#"{"querystring":{"filter":{"from":"x"}},"body":{"from":"y"}}"#;
        wire::call_bound(&provider, &source, &data, &[both], None)
            .await
            .unwrap();
        let got = seen.borrow_mut().pop().unwrap();
        assert_eq!(got.target, "https://example.test/sales?from=%22x%22");
        assert_eq!(
            got.body.as_deref(),
            Some(if shared { "from=%22y%22" } else { "from=y" })
        );
        if shared {
            data["partMedia"]["from"] = json!("text/plain");
            assert!(
                wire::call_bound(&provider, &source, &data, &[both], None)
                    .await
                    .is_err()
            );
            assert!(seen.borrow().is_empty());
            let body = r#"{"body":{"from":"y"}}"#;
            wire::call_bound(&provider, &source, &data, &[body], None)
                .await
                .unwrap();
            let got = seen.borrow_mut().pop().unwrap();
            assert_eq!(got.target, "https://example.test/sales");
            assert_eq!(got.body.as_deref(), Some("from=y"));
        }
    }
}
