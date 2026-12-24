//! Rules a Swagger 2.0 call shares with the 3.x kinds: a patch document type beside another
//! type is never chosen for the author (OA20-048, OA31-033), and a query API key goes no
//! further than its own origin, where a redirect may bring it back (OA31-113, OA31-115). A size
//! limit changes nothing for a response whose content is not read (OA31-117).
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options};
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

/// Each flaw a Swagger 2.0 parameter can have refuses its target with the reason, before any
/// request (OA20-018). An optional parameter that only lacks a known type is no such flaw: the
/// operation is called without it, and only a value for it is refused.
#[tokio::test]
async fn a_flawed_parameter_is_named_with_its_flaw() {
    const UNUSABLE: (&str, Option<&str>) = ("parameter-declaration-unusable", Some("unusable"));
    let array = |more: Value| {
        let mut array = json!({"type": "array", "items": {"type": "string"}});
        (array.as_object_mut().unwrap()).extend(more.as_object().unwrap().clone());
        array
    };
    let untyped = "declares no type that Swagger 2.0 defines";
    for (flaw, words) in [
        (json!({}), untyped),
        (json!({"type": "date"}), untyped),
        (json!({"type": "array"}), "is an array without items"),
        (json!({"type": "file"}), "has the type file"),
        (
            json!({"type": "array", "items": {"type": "array", "collectionFormat": "multi",
                "items": {"type": "string"}}}),
            "has items with collectionFormat",
        ),
        (
            array(json!({"collectionFormat": "multi"})),
            "collectionFormat \"multi\"",
        ),
        (
            array(json!({"collectionFormat": "json"})),
            "collectionFormat \"json\"",
        ),
    ] {
        for location in ["query", "header", "path", "formData"] {
            let form = location == "formData";
            if form && (words == untyped || flaw["type"] == "file")
                || (form || location == "query") && flaw["collectionFormat"] == "multi"
            {
                continue;
            }
            for required in [true, false] {
                if location == "path" && !required {
                    continue;
                }
                let mut parameter = json!({"name": "p", "in": location, "required": required});
                (parameter.as_object_mut().unwrap()).extend(flaw.as_object().unwrap().clone());
                if words == untyped && !required {
                    given(&parameter, "{}").await.unwrap();
                    let value = json!({location: {"p": "a"}}).to_string();
                    let (code, class, said) = given(&parameter, &value).await.unwrap_err();
                    let got = (code.as_str(), class.as_deref());
                    assert_eq!(
                        got,
                        ("parameter-unsendable", Some("cannotBeSent")),
                        "{said}"
                    );
                    assert!(said.contains("type"), "{said}");
                    continue;
                }
                let (code, class, said) = given(&parameter, "{}").await.unwrap_err();
                let got = (code.as_str(), class.as_deref());
                assert_eq!(got, UNUSABLE, "{location} {flaw}: {said}");
                assert!(said.contains(words), "{said}");
            }
        }
    }
    for (location, more) in [
        ("query", json!({"type": "string"})),
        ("body", json!({"schema": {}})),
    ] {
        let mut parameter = json!({"name": "p", "in": location, "required": "yes"});
        (parameter.as_object_mut().unwrap()).extend(more.as_object().unwrap().clone());
        let (code, class, said) = given(&parameter, "{}").await.unwrap_err();
        assert_eq!((code.as_str(), class.as_deref()), UNUSABLE, "{said}");
        assert!(
            said.contains("declares required as the string \"yes\""),
            "{said}"
        );
    }
}
/// A call with `input` of an operation with this parameter: that it is sent, or the code, class
/// and words that refuse it before any request.
async fn given(parameter: &Value, input: &str) -> Result<(), (String, Option<String>, String)> {
    let mut api = api(json!([JSON]));
    let item = json!({"post": {"parameters": [parameter],
        "responses": {"204": {"description": "empty"}}}});
    let path = if parameter["in"] == "path" {
        "/notes/{p}"
    } else {
        "/notes"
    };
    api["paths"] = json!({path: item});
    let source = source(KIND_20, &api, None);
    let binding = json!({"path": path, "method": "post"});
    let request = sdk::request(KIND_20, &source.data, &binding, None);
    let seen = Seen::default();
    let provider =
        OpenApi::default().with_transport(host_replies(seen.clone(), vec![(204, vec![], b"")]));
    let (result, why) = sdk::diagnosed(&provider, request, &[input]).await;
    assert_eq!(
        seen.borrow().len(),
        usize::from(result.is_ok()),
        "{parameter}"
    );
    if result.is_ok() {
        return Ok(());
    }
    let why = sdk::openapi(why.as_ref().expect("a reason"));
    let code = why.refusal().map_or("", |refusal| refusal.code());
    let class = why.class().map(|class| class.as_str().to_owned());
    Err((code.to_owned(), class, why.to_string()))
}

/// A first 401 past the size limit still asks for the credential, and a redirect past it is
/// still followed, in every kind.
#[tokio::test]
async fn a_size_limit_changes_nothing_for_a_login_question_or_a_redirect() {
    const LONG: &[u8] = b"longer than the limit";
    let key = json!({"type": "apiKey", "in": "header", "name": "X-Key"});
    let paths = json!({"/notes": {"get": {
        "security": [{"Key": []}],
        "responses": {"204": {"description": "empty"}}
    }}});
    let info = json!({"title": "Notes", "version": "1"});
    let context = json!({"credentials": {"https://notes.example.test": {"Key": "held"}}});
    for (kind, version) in [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.0"),
    ] {
        let document = if kind == KIND_20 {
            json!({"swagger": version, "info": info, "host": "notes.example.test",
                "schemes": ["https"], "securityDefinitions": {"Key": key}, "paths": paths})
        } else {
            json!({"openapi": version, "info": info,
                "servers": [{"url": "https://notes.example.test"}],
                "components": {"securitySchemes": {"Key": key}}, "paths": paths})
        };
        let source = source(kind, &document, None);
        let run = async |replies: Vec<Reply>| {
            let mut options = Options::default();
            options.limits.body_bytes = 8;
            let seen = Seen::default();
            let provider = (OpenApi::new(options).unwrap())
                .with_transport(host_replies(seen.clone(), replies));
            let result =
                wire::call(&provider, &source, "/notes", "get", &["{}"], Some(&context)).await;
            let targets: Vec<_> = seen.borrow().iter().map(|w| w.target.clone()).collect();
            (result, targets)
        };

        let (result, sent) = run(vec![(401, vec![], LONG)]).await;
        let error = result.unwrap_err();
        assert_eq!(error.code(), "CONTEXT_REQUIRED", "{version}");
        let offered = sdk::alternatives(&sdk::challenge(&error));
        assert_eq!(offered.len(), 1, "{version}");
        assert_eq!(sdk::credentials(&offered[0]), ["Key"], "{version}");
        assert_eq!(sent, ["https://notes.example.test/notes"], "{version}");

        let moved = vec![("location", "/moved")];
        let (result, sent) = run(vec![(302, moved, LONG), (204, vec![], b"")]).await;
        result.unwrap();
        let to = |path| format!("https://notes.example.test{path}");
        assert_eq!(sent, [to("/notes"), to("/moved")], "{version}");
    }
}
