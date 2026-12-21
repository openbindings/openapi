//! Server lists at scale: a list that many operations inherit is analyzed and charged to
//! `result_bytes` once, and a large list or a template with many variables stays usable.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{ErrorKind, KIND_30, KIND_31, OpenApi, Options};
use serde_json_compat::{Value, json};
use wire::{Seen, call, host, source};

const KINDS: [(&str, &str); 2] = [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")];

/// `operations` operations `GET /r{n}`, all inheriting the document's `servers`.
fn document(version: &str, servers: Value, operations: usize) -> Value {
    let paths: serde_json_compat::Map<String, Value> = (0..operations)
        .map(|n| {
            (
                format!("/r{n}"),
                json!({"get": {"responses": {"204": {"description": "empty"}}}}),
            )
        })
        .collect();
    json!({
        "openapi": version,
        "info": {"title": "Server lists", "version": "1"},
        "servers": servers,
        "paths": paths
    })
}

#[tokio::test]
async fn a_large_list_that_many_operations_inherit_is_charged_once() {
    for (kind, version) in KINDS {
        // 5,000 distinct servers, each declared twice alike, and one URL declared again
        // with other variables.
        let mut servers: Vec<Value> = (0..5_000)
            .map(|i| json!({"url": format!("https://s{i}.example.test")}))
            .collect();
        servers.extend(servers.clone());
        servers.push(json!({
            "url": "https://s7.example.test",
            "variables": {"unused": {"default": "x"}}
        }));
        let src = source(kind, &document(version, json!(servers), 8), None);
        // The list retains about 600 KiB. Charged once for each of the eight operations,
        // it would spend this budget twice over.
        let mut options = Options::default();
        options.result_bytes = 2 << 20;
        let pulled = sdk::pulled(&OpenApi::new(options.clone()).unwrap(), kind, &src.data).await;
        assert_eq!(sdk::added(&pulled).len(), 8);
        assert!(sdk::omissions(&pulled).is_empty());
        // Charged once, it still counts against a budget smaller than itself.
        options.result_bytes = 256 << 10;
        let error = sdk::pull(
            &OpenApi::new(options).unwrap(),
            sdk::empty(kind, &src.data),
            sdk::SOURCE,
        )
        .await
        .err()
        .map(sdk::operational)
        .unwrap();
        assert_eq!(error.code(), "result-limit", "{version}");
        // The repeated address with different variables needs a base URL of its own.
        let seen = Seen::default();
        let provider = OpenApi::default().with_transport(host(seen.clone()));
        for (url, target) in [
            (
                "https://s4999.example.test",
                "https://s4999.example.test/r7",
            ),
            ("https://s0.example.test", "https://s0.example.test/r7"),
        ] {
            let sent = seen.borrow().len();
            let context = json!({"server": {"url": url}});
            call(&provider, &src, "/r7", "get", &["{}"], Some(&context))
                .await
                .unwrap();
            assert_eq!(seen.borrow()[sent].target, target, "{version}");
        }
    }
}

#[tokio::test]
async fn a_template_with_many_variables_is_analyzed_in_one_pass() {
    const VARIABLES: usize = 20_000;
    for (kind, version) in KINDS {
        let mut url = "https://{v0}.example.test".to_owned();
        let mut variables = serde_json_compat::Map::new();
        for i in 0..VARIABLES {
            if i > 0 {
                url.push_str(&format!("/{{v{i}}}"));
            }
            variables.insert(format!("v{i}"), json!({"default": "d", "enum": ["d", "e"]}));
        }
        let servers = json!([{"url": url, "variables": variables}]);
        let src = source(kind, &document(version, servers, 4), None);
        let pulled = sdk::pulled(&OpenApi::default(), kind, &src.data).await;
        assert_eq!(sdk::added(&pulled).len(), 4, "{version}");
        assert!(sdk::omissions(&pulled).is_empty(), "{version}");
    }
}

/// Options whose client request-target budget is `bytes`.
fn target_budget(bytes: usize) -> Options {
    let mut options = Options::default();
    options.limits.target_bytes = bytes;
    options
}

#[tokio::test]
async fn a_template_is_expanded_within_the_request_target_budget() {
    for (kind, version) in KINDS {
        // One variable used 64 times: its default is expanded once per use.
        let url = format!("https://api.example.test/{}", "{p}".repeat(64));
        let servers =
            |default: &str| json!([{"url": url, "variables": {"p": {"default": default}}}]);
        let fits = source(kind, &document(version, servers(&"a".repeat(32)), 1), None);
        let pulled = sdk::pulled(
            &OpenApi::new(target_budget(4096)).unwrap(),
            kind,
            &fits.data,
        )
        .await;
        assert_eq!(sdk::added(&pulled).len(), 1, "{version}");
        // 64 uses of 64 bytes are longer than the 4 KiB budget: the analysis stops there,
        // as an exhausted budget, before the expansion grows past it.
        let long = source(kind, &document(version, servers(&"a".repeat(64)), 1), None);
        let error = sdk::pull(
            &OpenApi::new(target_budget(4096)).unwrap(),
            sdk::empty(kind, &long.data),
            sdk::SOURCE,
        )
        .await
        .err()
        .map(sdk::operational)
        .unwrap();
        assert_eq!(
            (error.kind(), error.code()),
            (ErrorKind::Limit, "target-limit"),
            "{version}"
        );
    }
}

#[tokio::test]
async fn supplied_variables_are_expanded_within_the_request_target_budget() {
    for (kind, version) in KINDS {
        let url = format!("https://api.example.test/{}", "{p}".repeat(64));
        let mut document = document(
            version,
            json!([{"url": url, "variables": {"p": {"default": "x"}}}]),
            1,
        );
        document["components"] =
            json!({"securitySchemes": {"Token": {"type": "http", "scheme": "bearer"}}});
        document["security"] = json!([{"Token": []}]);
        let src = source(kind, &document, None);
        let seen = Seen::default();
        let provider = OpenApi::new(target_budget(4096))
            .unwrap()
            .with_transport(host(seen.clone()));
        let context = |value: &str| json!({"server": {"variables": {"p": value}}});
        // Within the budget, the destination is known and its credential is asked for.
        let error = call(
            &provider,
            &src,
            "/r0",
            "get",
            &["{}"],
            Some(&context(&"b".repeat(32))),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "CONTEXT_REQUIRED", "{version}");
        // Supplied values expanding past the budget name no destination: refused before
        // any credential is asked for, and before the host.
        let error = call(
            &provider,
            &src,
            "/r0",
            "get",
            &["{}"],
            Some(&context(&"b".repeat(64))),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), "ERR_REFUSED", "{version}");
        assert!(seen.borrow().is_empty());
    }
}

/// A known target and a supplied credential let preflight disprove readiness.
/// A missing credential still gets its own challenge. Neither case sends a
/// request until invocation.
#[tokio::test]
async fn a_literal_path_can_exceed_the_target_limit_after_server_election() {
    use openbindings_openapi::{KIND_20, KIND_32, Preflight};
    let origin = "https://example.test";
    let credential = json!({"credentials":{(origin):{"key":"synthetic"}}});
    let security = json!({"key":{"in":"header","type":"apiKey","name":"X-Key"}});
    for (kind, version) in [(KIND_20, "2.0"), KINDS[0], KINDS[1], (KIND_32, "3.2.0")] {
        let mut api = document(version, json!([{"url":origin}]), 1);
        if kind == KIND_20 {
            let object = api.as_object_mut().unwrap();
            object.remove("openapi");
            object.remove("servers");
            api["swagger"] = json!(version);
            api["host"] = json!("example.test");
            api["schemes"] = json!(["https"]);
            api["securityDefinitions"] = security.clone();
        } else {
            api["components"]["securitySchemes"] = security.clone();
        }
        api["security"] = json!([{"key":[]}]);
        let src = source(kind, &api, None);
        let target = format!("{origin}/r0");
        for n in [target.len(), target.len() - 1] {
            let seen = Seen::default();
            let provider = OpenApi::new(target_budget(n))
                .unwrap()
                .with_transport(host(seen.clone()));
            let data = json!({"method":"get","path":"/r0"});
            let req = sdk::request(kind, &src.data, &data, None);
            assert!(matches!(
                sdk::checked_preflight(&provider, &req).unwrap(),
                Preflight::Challenge(_)
            ));
            let req = req.with_context(sdk::context(&credential));
            let flight = sdk::checked_preflight(&provider, &req).unwrap();
            assert!(seen.borrow().is_empty());
            let (result, detail) = sdk::diagnosed(&provider, req, &[]).await;
            if n == target.len() {
                assert!(matches!(flight, Preflight::Ready));
                result.unwrap();
                let trace = seen.borrow();
                assert_eq!(trace.len(), 1);
                assert_eq!(trace[0].target, target);
                assert_eq!(trace[0].header("x-key"), Some("synthetic"));
            } else {
                let Preflight::Refused(reason) = flight else {
                    panic!("expected a target limit for {version}")
                };
                assert_eq!(reason.code(), "request-unbuildable");
                assert_eq!(reason.remedy().kind(), "implementationLimit");
                assert_eq!(reason.remedy().target(), "limits.target_bytes");
                assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
                let diagnosis = sdk::openapi(detail.as_ref().unwrap());
                assert_eq!(diagnosis.refusal().unwrap().code(), reason.code());
                assert!(seen.borrow().is_empty());
            }
        }
    }
}
