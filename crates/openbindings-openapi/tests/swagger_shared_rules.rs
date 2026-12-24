//! Rules a Swagger 2.0 call shares with the 3.x kinds: a patch document type beside another
//! type is never chosen for the author (OA20-048, OA31-033), and a query API key goes no
//! further than its own origin, where a redirect may bring it back (OA31-113, OA31-115).
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, OpenApi};
use serde_json_compat::{Value, json};
use wire::{Reply, Seen, Wire, host_replies, source};

const PATCH: &str = "application/json-patch+json";
const JSON: &str = "application/json";

fn api(consumes: Value) -> Value {
    json!({
        "swagger": "2.0",
        "info": {"title": "Notes", "version": "1"},
        "host": "notes.example.test",
        "schemes": ["https"],
        "securityDefinitions": {"Query": {"type": "apiKey", "in": "query", "name": "key"}},
        "paths": {"/notes": {
            "get": {"security": [{"Query": []}], "responses": {"204": {"description": "empty"}}},
            "post": {
                "consumes": consumes,
                "parameters": [{"name": "body", "in": "body", "required": true, "schema": {}}],
                "responses": {"204": {"description": "empty"}}
            }
        }}
    })
}

/// Whether the call completed, or why it was refused, and every request it sent.
async fn call(
    api: &Value,
    binding: Value,
    context: Option<Value>,
    input: &str,
    replies: Vec<Reply>,
) -> (Result<(), Option<String>>, Vec<Wire>) {
    let source = source(KIND_20, api, None);
    let request = sdk::request(KIND_20, &source.data, &binding, context.as_ref());
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host_replies(seen.clone(), replies));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    let refusal = || Some(sdk::openapi(why.as_ref()?).refusal()?.code().to_owned());
    let sent = seen.borrow().clone();
    (result.map(|_| ()).map_err(|_| refusal()), sent)
}

#[tokio::test]
async fn a_patch_document_type_beside_another_needs_media() {
    let input = r#"{"body":[{"op":"remove","path":"/a"}]}"#;
    let binding = json!({"path": "/notes", "method": "post"});
    let done: Reply = (204, vec![], b"");
    for beside in [JSON, "application/merge-patch+json"] {
        let api = api(json!([PATCH, beside]));
        let (result, sent) = call(&api, binding.clone(), None, input, vec![done.clone()]).await;
        assert_eq!(result, Err(Some("request-media-unchosen".into())));
        assert!(sent.is_empty(), "{sent:?}");
        for media in [PATCH, beside] {
            let mut binding = binding.clone();
            binding["media"] = json!(media);
            let (result, sent) = call(&api, binding, None, input, vec![done.clone()]).await;
            assert_eq!(result, Ok(()));
            assert_eq!(sent[0].header("content-type"), Some(media));
        }
    }
    let (result, sent) = call(&api(json!([PATCH])), binding, None, input, vec![done]).await;
    assert_eq!(result, Ok(()));
    assert_eq!(sent[0].header("content-type"), Some(PATCH));
}

#[tokio::test]
async fn a_redirect_repeats_a_query_key_only_at_its_own_origin() {
    let moved = |to: &'static str| (307, vec![("location", to)], &b""[..]);
    let away = "https://other.example.test/notes";
    let away_with_key = "https://other.example.test/notes?key=fake-key";
    let back = "https://notes.example.test/back?key=fake-key";
    let context = json!({"credentials": {"https://notes.example.test": {"Query": "fake-key"}}});
    for (replies, followed, completes) in [
        (
            vec![moved(away), moved(back), (204, vec![], b"")],
            vec![away, back],
            true,
        ),
        (vec![moved(away_with_key)], vec![], false),
        (
            vec![moved(away), moved(back), moved(away_with_key)],
            vec![away, back],
            false,
        ),
    ] {
        let binding = json!({"path": "/notes", "method": "get"});
        let (result, sent) = call(
            &api(json!([JSON])),
            binding,
            Some(context.clone()),
            "{}",
            replies,
        )
        .await;
        assert_eq!(result.is_ok(), completes, "{result:?}");
        let sent: Vec<_> = sent.iter().map(|wire| wire.target.as_str()).collect();
        let mut expected = vec!["https://notes.example.test/notes?key=fake-key"];
        expected.extend(followed);
        assert_eq!(sent, expected);
    }
}
