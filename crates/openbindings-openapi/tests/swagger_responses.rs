//! How a Swagger 2.0 reply is read where the Response Object its status selects decides more
//! than the received `Content-Type` does: a declared file is its octets (OA20-042), and an
//! empty reply where no `schema` is declared is no value (OA20-043).
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{CODE_RESPONSE, KIND_20, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Seen, host_replies, source};

const JSON: &str = "application/json";

/// A GET at `/items` with these responses and `produces`.
fn api(produces: Value, responses: Value) -> Value {
    json!({
        "swagger": "2.0",
        "info": {"title": "Items", "version": "1"},
        "host": "items.example.test",
        "schemes": ["https"],
        "produces": produces,
        "definitions": {
            "Download": {"$ref": "#/definitions/File"},
            "File": {"type": "file"},
            "Loop": {"$ref": "#/definitions/Loop"}
        },
        "responses": {"Export": {"description": "file", "schema": {"type": "file"}}},
        "paths": {"/items": {"get": {"operationId": "items", "responses": responses}}}
    })
}
/// One Response Object declaring `schema`.
fn with(schema: Value) -> Value {
    json!({"description": "items", "schema": schema})
}

/// The values one call gave, or its terminal code, for a reply of `status` and `body`.
async fn reply(
    api: &Value,
    more: Value,
    status: u16,
    media: Option<&'static str>,
    body: &'static [u8],
) -> Result<Vec<String>, String> {
    let mut binding = json!({"path": "/items", "method": "get"});
    for (name, value) in more.as_object().unwrap() {
        binding[name.as_str()] = value.clone();
    }
    let source = source(KIND_20, api, None);
    let request = sdk::request(KIND_20, &source.data, &binding, None);
    let seen = Seen::default();
    let headers = media.map(|media| ("content-type", media));
    let host = host_replies(
        seen.clone(),
        vec![(status, headers.into_iter().collect(), body)],
    );
    let provider = OpenApi::default().with_transport(host);
    let (result, _) = sdk::diagnosed(&provider, request, &["{}"]).await;
    assert_eq!(seen.borrow().len(), 1, "{result:?}");
    result.map_err(|error| error.code().to_owned())
}

#[tokio::test]
async fn a_declared_file_is_its_octets_whatever_its_content_type() {
    let object = br#"{"a":1}"#;
    let base64 = Ok(vec![r#""eyJhIjoxfQ==""#.to_owned()]);
    for schema in [
        json!({"type": "file"}),
        json!({"$ref": "#/definitions/Download"}),
    ] {
        let api = api(json!([JSON]), json!({"200": with(schema)}));
        for media in [
            None,
            Some(JSON),
            Some("text/csv"),
            Some("application/pdf"),
            Some("json"),
        ] {
            let found = reply(&api, json!({}), 200, media, object).await;
            assert_eq!(found, base64, "{media:?}");
        }
        // Octets that are no text in the charset named are still the file.
        let csv = Some("text/csv; charset=iso-8859-1");
        let found = reply(&api, json!({}), 200, csv, b"caf\xe9").await;
        assert_eq!(found, Ok(vec![r#""Y2Fm6Q==""#.into()]));
        // An empty file is an empty string, and an empty untyped reply no value.
        let found = reply(&api, json!({}), 200, Some(JSON), b"").await;
        assert_eq!(found, Ok(vec![r#""""#.into()]));
        assert_eq!(reply(&api, json!({}), 200, None, b"").await, Ok(vec![]));
    }
    // Through a response reference, and `output` can decode an ASCII file.
    let shared = api(
        json!(["text/csv"]),
        json!({"default": {"$ref": "#/responses/Export"}}),
    );
    let found = reply(
        &shared,
        json!({"output": "$base64decode($)"}),
        200,
        Some("text/csv"),
        b"a,b",
    );
    assert_eq!(found.await, Ok(vec![r#""a,b""#.into()]));
}

#[tokio::test]
async fn only_the_response_the_status_selects_declares_a_file() {
    let object = br#"{"a":1}"#;
    let read = Ok(vec![r#"{"a":1}"#.to_owned()]);
    let base64 = Ok(vec![r#""eyJhIjoxfQ==""#.to_owned()]);
    let failure = json!({"failure": ["404"]});
    let file = || with(json!({"type": "file"}));
    let plain = || with(json!({"type": "object"}));
    let one = api(json!([JSON]), json!({"200": file(), "404": plain()}));
    assert_eq!(
        reply(&one, failure.clone(), 404, Some(JSON), object).await,
        read
    );
    assert_eq!(reply(&one, json!({}), 201, Some(JSON), object).await, read);
    let other = api(json!([JSON]), json!({"200": plain(), "404": file()}));
    assert_eq!(
        reply(&other, json!({}), 200, Some(JSON), object).await,
        read
    );
    assert_eq!(
        reply(&other, failure, 404, Some(JSON), object).await,
        base64
    );
    // Neither a file below the root nor a reference that ends nowhere declares one.
    for schema in [
        json!({"allOf": [{"type": "file"}]}),
        json!({"$ref": "#/definitions/Loop"}),
        json!({"$ref": "#/definitions/Nowhere"}),
    ] {
        let api = api(json!([JSON]), json!({"200": with(schema.clone())}));
        let found = reply(&api, json!({}), 200, Some(JSON), object).await;
        assert_eq!(found, read, "{schema}");
    }
}

#[tokio::test]
async fn response_media_is_checked_before_a_file_is_read() {
    let api = api(
        json!(["text/csv", JSON]),
        json!({"200": with(json!({"type": "file"}))}),
    );
    let chosen = json!({"responseMedia": "text/csv"});
    let found = reply(&api, chosen.clone(), 200, Some("text/csv"), b"a,b").await;
    assert_eq!(found, Ok(vec![r#""YSxi""#.into()]));
    let found = reply(&api, chosen, 200, Some(JSON), b"{}").await;
    assert_eq!(found, Err(CODE_RESPONSE.into()));
}

#[tokio::test]
async fn an_empty_reply_is_no_value_where_no_schema_is_declared() {
    let bare = || json!({"description": "items"});
    let api = api(
        json!([JSON]),
        json!({"200": bare(), "201": with(json!({"type": "object"})), "404": bare()}),
    );
    let failure = || json!({"failure": ["404"]});
    for media in [
        None,
        Some(JSON),
        Some("text/plain"),
        Some("application/pdf"),
        Some("json"),
    ] {
        assert_eq!(
            reply(&api, json!({}), 200, media, b"").await,
            Ok(vec![]),
            "{media:?}"
        );
        // A mapped failure completes with its value, here none.
        assert_eq!(
            reply(&api, failure(), 404, media, b"").await,
            Ok(vec![]),
            "{media:?}"
        );
    }
    // Content that arrives anyway is read by its type.
    let found = reply(&api, json!({}), 200, Some(JSON), b"[1]").await;
    assert_eq!(found, Ok(vec!["[1]".into()]));
    // A declared schema, and a status no response covers, keep the general rule.
    for status in [201, 202] {
        let found = reply(&api, json!({}), status, Some(JSON), b"").await;
        assert_eq!(found, Err(CODE_RESPONSE.into()), "{status}");
        let found = reply(&api, json!({}), status, Some("text/plain"), b"").await;
        assert_eq!(found, Ok(vec![r#""""#.into()]), "{status}");
    }
}

#[tokio::test]
async fn the_charset_of_a_json_type_is_not_compared_with_response_media() {
    let problem = "application/problem+json; charset=utf-8";
    let api = api(
        json!([
            JSON,
            "application/json; charset=utf-8",
            problem,
            "text/csv; charset=utf-8"
        ]),
        json!({"200": with(json!({"type": "object"}))}),
    );
    let call = async |chosen: &str, received| {
        reply(
            &api,
            json!({"responseMedia": chosen}),
            200,
            Some(received),
            b"{}",
        )
        .await
    };
    let read = Ok(vec!["{}".to_owned()]);
    let chosen = "application/json; charset=utf-8";
    assert_eq!(call(chosen, JSON).await, read);
    assert_eq!(call(chosen, "application/json; charset=ascii").await, read);
    assert_eq!(call(problem, "application/problem+json").await, read);
    // Another type, and the charset of a text type, still count.
    for (chosen, received) in [
        (chosen, "application/problem+json"),
        ("text/csv; charset=utf-8", "text/csv"),
    ] {
        assert_eq!(
            call(chosen, received).await,
            Err(CODE_RESPONSE.into()),
            "{received}"
        );
    }
}

#[tokio::test]
async fn a_pull_projects_a_file_as_base64_and_names_no_media() {
    for produces in [
        json!([JSON]),
        json!(["*/*"]),
        json!(["text/csv", "application/pdf", JSON]),
    ] {
        let api = api(
            produces.clone(),
            json!({"200": with(json!({"type": "file"}))}),
        );
        let data = sdk::source_data(&api, None);
        let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data)
            .await
            .ok()
            .unwrap();
        let report = sdk::result_json(&pulled.result);
        let key = sdk::binding_for(&pulled.result, "/items", "get").expect("the GET is offered");
        let binding = &report["additions"]["bindings"][key.as_str()];
        assert!(binding["data"].get("responseMedia").is_none(), "{binding}");
        let operation = binding["operation"].as_str().unwrap();
        let output = &report["additions"]["operations"][operation]["output"];
        assert_eq!(
            output,
            &json!({"type": "string", "contentEncoding": "base64"}),
            "{produces}"
        );
        // What a call gives satisfies it.
        assert!(sdk::satisfies(&sdk::value(output), r#""eyJhIjoxfQ==""#));
    }
}

/// An operation is called whatever its `responses` leaves out, and the reply is read by its
/// `Content-Type` (OA20-010).
#[tokio::test]
async fn an_operation_without_responses_is_called_and_pulled() {
    let mut api = api(json!([JSON]), Value::Null);
    api["paths"]["/items"]["get"] = json!({"operationId": "items"});
    let read = Ok(vec![r#"{"a":1}"#.to_owned()]);
    let body = br#"{"a":1}"#;
    assert_eq!(reply(&api, json!({}), 200, Some(JSON), body).await, read);
    let gone = reply(&api, json!({}), 404, Some(JSON), body).await;
    assert_eq!(gone, Err("openbindings.openapi.status".into()));
    let data = sdk::source_data(&api, None);
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data).await;
    let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
    assert!(sdk::binding_for(&pulled.result, "/items", "get").is_some());
}

/// `produces` may list no type for a response that has a schema. The call sends no `Accept`
/// (OA20-041), and a pull leaves the output open and says why. A file is one value whatever
/// its type.
#[tokio::test]
async fn a_schema_without_produces_is_called_and_leaves_the_output_open() {
    const UNLISTED: &str = "openbindings.openapi.response-media-unlisted";
    for (schema, output, noted) in [
        (json!({"type": "object"}), json!({}), true),
        (
            json!({"type": "file"}),
            json!({"type": "string", "contentEncoding": "base64"}),
            false,
        ),
    ] {
        let api = api(json!([]), json!({"200": with(schema)}));
        let data = sdk::source_data(&api, None);
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let binding = json!({"path": "/items", "method": "get"});
        let request = sdk::request(KIND_20, &data, &binding, None);
        assert!(sdk::drive(&provider, request, &["{}"]).await.1.is_ok());
        assert!(seen.borrow()[0].header("accept").is_none());

        let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data).await;
        let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
        let result = sdk::result_json(&pulled.result);
        let operation = &result["additions"]["operations"]["items"];
        assert_eq!(operation["output"], output, "{result}");
        let row = &result["report"]["added"][0];
        assert_eq!(row.to_string().contains(UNLISTED), noted, "{row}");
    }
}

/// `responseMedia` is compared with `produces`, whatever the response declares, and an empty
/// reply without a schema leaves it nothing to check (OA20-041, OA20-043).
#[tokio::test]
async fn response_media_needs_only_a_type_that_produces_lists() {
    let api = api(json!([JSON]), json!({"200": {"description": "items"}}));
    let selected = json!({"responseMedia": JSON});
    let empty = reply(&api, selected.clone(), 200, Some("text/html"), b"").await;
    assert_eq!(empty, Ok(vec![]));
    let read = reply(&api, selected.clone(), 200, Some(JSON), b"1").await;
    assert_eq!(read, Ok(vec!["1".to_owned()]));
    let other = reply(&api, selected, 200, Some("text/html"), b"1").await;
    assert_eq!(other, Err(CODE_RESPONSE.into()));
    let binding = json!({"path": "/items", "method": "get", "responseMedia": "text/csv"});
    sdk::assert_refused(
        KIND_20,
        &api,
        &binding,
        &json!({}),
        "response-media-unmatched",
    )
    .await;
}
