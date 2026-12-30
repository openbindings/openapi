//! A description that is made here, pulled again by somebody who has only that, and mounted.
mod support;
use openbindings_invocation::CancellationToken;
use openbindings_openapi::{KIND_31, KIND_32, OpenApi};
use openbindings_openapi_exposure::{Edition, Mounts, Place};
use openbindings_source_pull::{PullRequest, SourcePullerExt};
use serde_json::{Value, json};
use support::*;

#[tokio::test]
async fn a_pull_of_the_description_finds_every_method_again() {
    let text = json!({"type": "string"});
    let shape = object(json!({"id": text, "note": text}), &["id"]);
    let item = document(json!({"use": {"input": shape, "output": false}}));
    let methods = [
        "GET", "HEAD", "DELETE", "OPTIONS", "TRACE", "PUT", "QUERY", "COPY", "Copy", "M-SEARCH",
    ];
    for edition in [Edition::V31, Edition::V32] {
        for method in methods {
            for place in [
                Place::at(method, "/items/{id}"),
                Place::at(method, "/items/{id}").whole_body(),
            ] {
                let Ok(all) = set(&item, vec![("use", place)]) else {
                    assert_eq!(method, "TRACE");
                    continue;
                };
                let Ok(described) = all.describe_for(&address(), edition) else {
                    assert_eq!(edition, Edition::V31);
                    assert!(
                        !["GET", "HEAD", "DELETE", "OPTIONS", "TRACE", "PUT"].contains(&method)
                    );
                    continue;
                };
                let kind = match edition {
                    Edition::V31 => KIND_31,
                    _ => KIND_32,
                };
                let empty = conformant(&json!({"openbindings": "0.2.0", "operations": {},
                    "sources": {"api": {"kind": kind, "data": {"document": described.openapi}}}}));
                let request = PullRequest::new(empty, "api");
                let pulled = OpenApi::default()
                    .pull_source(request, CancellationToken::new())
                    .await;
                let pulled = pulled.unwrap_or_else(|why| panic!("{method}: {why:?}"));
                let (_, pulled) = pulled.into_pulled().expect("it asks for nothing");
                let raw: Value = serde_json::from_str(&pulled.value().text()).unwrap();
                let bindings = raw["bindings"].as_object().unwrap();
                assert_eq!(bindings.len(), 1, "{method}: {raw}");
                let (key, binding) = bindings.iter().next().unwrap();
                assert_eq!(binding["operation"], "use");
                // A pull names what goes in the body `payload`.
                let members = &raw["operations"]["use"]["input"]["properties"];
                let input = match members.get("payload") {
                    Some(_) => json!({"id": "7", "payload": {"note": "a b"}}),
                    None => json!({"id": "7", "note": "a b"}),
                };
                let own = described.document.value().text().into_owned();
                let own: Value = serde_json::from_str(&own).unwrap();
                let own = &own["bindings"]["use.http"]["data"];
                for name in ["path", "method", "additionalMethod"] {
                    assert_eq!(binding["data"].get(name), own.get(name), "{method}");
                }

                let mounts = Mounts::new(&pulled, [&**key])
                    .unwrap_or_else(|why| panic!("{method}: {why:?}"));
                let host = Host::mounted(mounts, Gives::One(None));
                let seen = call_with(&host, &pulled, key, Some(&input.to_string()), None).await;
                assert_eq!(seen.error, None, "{method}");
                assert_eq!(host.heads.lock().unwrap()[0].method.as_str(), method);
                let (_, got) = host.reached.lock().unwrap().pop().unwrap();
                let got: Value = serde_json::from_str(&got.unwrap().text()).unwrap();
                assert_eq!(got, input, "{method}");
            }
        }
    }
}
