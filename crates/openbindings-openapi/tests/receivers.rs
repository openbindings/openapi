//! Explicit receiver discovery operates on source data without preparing a binding.
use openbindings::JsonValue;
use openbindings_openapi::{
    Cancellation, ErrorKind, KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options, ResourceInput,
    diagnostics::Code,
    receivers::{Inventory, Parent},
};
use serde_json_compat::{Value, json};

fn source(doc: Value) -> JsonValue {
    JsonValue::parse(json!({"document":doc}).to_string()).unwrap()
}
fn inspect(kind: &str, doc: Value) -> Inventory {
    OpenApi::default()
        .receivers(kind, &source(doc), &Cancellation::default())
        .unwrap()
}

#[test]
fn declarations_are_not_methods_and_names_are_not_identity() {
    let doc = json!({"openapi":"3.2.0","paths":{},
        "webhooks":{
            "x-/~":{"post":{"operationId":"repeat"},"query":{"operationId":"repeat"},"additionalOperations":{"PROPFIND":{}}},
            "other":{"put":{"operationId":"repeat"}},
            "empty":{}
        }
    });
    let report = inspect(KIND_32, doc.clone());
    assert_eq!(inspect(KIND_32, doc), report);
    assert!(report.deferred.is_empty(), "{report:?}");
    assert_eq!(report.declarations.len(), 3);
    assert_eq!(report.methods.len(), 4);
    let hook = report
        .declarations
        .iter()
        .position(|d| d.name == "x-/~")
        .unwrap();
    assert_eq!(report.declarations[hook].site.pointer, "/webhooks/x-~1~0");
    let mut tokens = report
        .methods
        .iter()
        .filter(|m| m.declaration == hook)
        .map(|m| m.method.as_str())
        .collect::<Vec<_>>();
    tokens.sort();
    assert_eq!(tokens, ["POST", "PROPFIND", "QUERY"]);
}

#[test]
fn callbacks_survive_an_unbindable_parent_and_a_broken_neighbor() {
    for (kind, version) in [(KIND_30, "3.0.3"), (KIND_32, "3.2.0")] {
        let report = inspect(
            kind,
            json!({"openapi":version,
                "paths":{"/orders":{"post":{
                    "requestBody":{"required":true,"content":{"unsupported/format":{}}},
                    "callbacks":{"orderUpdated":{"$ref":"#/components/callbacks/send"},
                        "lost":{"$ref":"https://missing.example/remote#/orderUpdated"}}
                }}},
                "components":{"callbacks":{"send":{"{$request.body#/callbackUrl}":{"post":{},"put":{}}}}}
            }),
        );
        assert_eq!(report.declarations.len(), 2, "{report:?}");
        assert_eq!(report.methods.len(), 2, "{report:?}");
        for method in &report.methods {
            let callback = &report.declarations[method.declaration];
            assert_eq!(callback.name, "orderUpdated");
            assert_eq!(
                method.expression.as_deref(),
                Some("{$request.body#/callbackUrl}")
            );
            assert!(
                matches!(&callback.parent,Some(Parent::Path{path,method,site}) if path=="/orders" && method=="POST" && site.pointer=="/paths/~1orders/post")
            );
            assert!(
                method
                    .site
                    .pointer
                    .starts_with("/components/callbacks/send/{$request.body#~1callbackUrl}/")
            );
        }
        assert_eq!(report.deferred.len(), 1);
        assert_eq!(
            report.declarations[report.deferred[0].declaration.unwrap()].name,
            "lost"
        );
    }
}

#[test]
fn nested_references_do_not_merge_uses_or_loop() {
    let report = inspect(
        KIND_31,
        json!({"openapi":"3.1.0","paths":{},
            "webhooks":{"left":{"$ref":"#/components/pathItems/h"},"right":{"$ref":"#/components/pathItems/h"},
                "cycle":{"$ref":"#/webhooks/cycle"}},
            "components":{"pathItems":{"h":{"post":{"callbacks":{"nested":{"{$url}":{"$ref":"#/components/pathItems/h"}}}}}}}
        }),
    );
    assert_eq!(report.declarations.len(), 5, "{report:?}");
    assert_eq!(report.methods.len(), 2);
    assert_eq!(report.methods[0].site, report.methods[1].site);
    assert_ne!(report.methods[0].path_item, report.methods[1].path_item);
    assert_eq!(report.deferred.len(), 3, "{report:?}");
    assert!(
        report
            .deferred
            .iter()
            .all(|r| r.code == Code::ReferenceCycle)
    );
    for i in 0..2 {
        assert!(
            report
                .declarations
                .iter()
                .any(|c| c.parent == Some(Parent::Receiver(i)))
        );
    }
}

#[test]
fn supplied_resources_have_separate_locations() {
    let mut options = Options::default();
    options.resources.push(
        ResourceInput::at(
            "https://orders.example/extra",
            br#"{"openapi":"3.1.0","components":{"pathItems":{"receive":{"post":{"parameters":[]}}}}}"#.as_slice(),
        )
        .unwrap(),
    );
    let adapter = OpenApi::new(options).unwrap();
    let data = JsonValue::parse(
        json!({"location":"https://orders.example/root","document":{
            "openapi":"3.1.0","webhooks":{"event":{"parameters":[{"in":"header","name":"X-Event","schema":{"type":"string"}}],"$ref":"extra#/components/pathItems/receive"}}
        }})
        .to_string(),
    )
    .unwrap();
    let report = adapter
        .receivers(KIND_31, &data, &Cancellation::default())
        .unwrap();
    assert_eq!(report.methods.len(), 1, "{report:?}");
    assert_eq!(report.methods[0].path_item.resource, 0);
    assert_eq!(report.methods[0].site.resource, 1);
    let path = report.methods[0].path_parameters.as_ref().unwrap();
    assert_eq!(path.resource, 0);
    assert_eq!(path.pointer, "/webhooks/event/parameters");
    let local = report.methods[0].operation_parameters.as_ref().unwrap();
    assert_eq!(local.resource, 1);
    assert_eq!(
        local.pointer,
        "/components/pathItems/receive/post/parameters"
    );
    assert_eq!(
        report.methods[0].site.pointer,
        "/components/pathItems/receive/post"
    );
}

#[test]
fn limits_cancellation_and_unsupported_are_distinct_from_empty() {
    let api = OpenApi::default();
    let token = Cancellation::default();
    let empty = source(json!({"openapi":"3.0.3","paths":{}}));
    let report = api.receivers(KIND_30, &empty, &token).unwrap();
    assert!(
        report.methods.is_empty() && report.declarations.is_empty() && report.deferred.is_empty()
    );
    assert_eq!(
        api.receivers(KIND_20, &source(json!({"swagger":"2.0"})), &token)
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported
    );
    let wide = source(
        json!({"openapi":"3.1.0","webhooks":{"a":{"post":{},"put":{}},"b":{"post":{},"put":{}}}}),
    );
    let mut options = Options::default();
    options.limits.descriptor_work = 6;
    assert_eq!(
        OpenApi::new(options)
            .unwrap()
            .receivers(KIND_31, &wide, &token)
            .unwrap_err()
            .kind(),
        ErrorKind::Limit
    );
    let mut options = Options::default();
    options.limits.operations = 1;
    assert_eq!(
        OpenApi::new(options)
            .unwrap()
            .receivers(KIND_31, &wide, &token)
            .unwrap_err()
            .kind(),
        ErrorKind::Limit
    );
    let mut options = Options::default();
    options.result_bytes = 1;
    assert_eq!(
        OpenApi::new(options)
            .unwrap()
            .receivers(KIND_31, &wide, &token)
            .unwrap_err()
            .kind(),
        ErrorKind::Limit
    );
    token.cancel();
    assert_eq!(
        api.receivers(KIND_31, &wide, &token).unwrap_err().kind(),
        ErrorKind::Cancelled
    );
}

#[test]
#[ignore = "requires original files github31 and petstore31 in RECEIVER_ORIGINALS"]
fn unmodified_31_descriptions() {
    let dir = std::path::PathBuf::from(std::env::var("RECEIVER_ORIGINALS").unwrap());
    for (file, count) in [("petstore31", 1), ("github31", 277)] {
        let document = std::fs::read_to_string(dir.join(file)).unwrap();
        let data = JsonValue::parse(json!({"document":document}).to_string()).unwrap();
        // The GitHub original exceeds the library's default 8 MiB document
        // budget. Keep its original bytes and exercise the CLI host budgets.
        let mut options = Options::default();
        if file == "github31" {
            assert_eq!(
                OpenApi::default()
                    .receivers(KIND_31, &data, &Cancellation::default())
                    .unwrap_err()
                    .kind(),
                ErrorKind::Limit
            );
            options.limits.document_bytes = 72 << 20;
            options.limits.nodes = 3_000_000;
            options.graph_limits.original_bytes = 72 << 20;
            options.graph_limits.nodes = 3_000_000;
            options.graph_limits.retained_bytes = 288 << 20;
        }
        let report = OpenApi::new(options)
            .unwrap()
            .receivers(KIND_31, &data, &Cancellation::default())
            .unwrap();
        eprintln!(
            "{file}: {} declarations, {} methods, {} deferred",
            report.declarations.len(),
            report.methods.len(),
            report.deferred.len()
        );
        assert_eq!(report.declarations.len(), count);
        assert_eq!(report.methods.len(), count);
        assert!(report.deferred.is_empty(), "{:?}", report.deferred.first());
    }
}

#[test]
#[ignore = "requires order descriptions in RECEIVER_ORDERS"]
fn supplied_order_descriptions() {
    let dir = std::path::PathBuf::from(std::env::var("RECEIVER_ORDERS").unwrap());
    for (file, kind) in [
        ("webhook", KIND_31),
        ("callback", KIND_30),
        ("callback32", KIND_32),
        ("broken", KIND_32),
    ] {
        let document = std::fs::read_to_string(dir.join(format!("{file}.json"))).unwrap();
        let data = JsonValue::parse(json!({"document":document}).to_string()).unwrap();
        let report = OpenApi::default()
            .receivers(kind, &data, &Cancellation::default())
            .unwrap();
        eprintln!("{file}: {report:?}");
        assert_eq!(report.declarations.len(), 1);
        let event = &report.declarations[0];
        assert_eq!(event.name, "orderUpdated");
        assert_eq!(event.parent.is_some(), file != "webhook");
        assert_eq!(report.methods.len(), usize::from(file != "broken"));
        assert_eq!(report.deferred.len(), usize::from(file == "broken"));
        if file == "broken" {
            assert_eq!(report.deferred[0].code, Code::MissingResourceBase);
            assert_eq!(
                report.deferred[0].site.pointer,
                "/paths/~1orders/post/callbacks/orderUpdated/$ref"
            );
        }
    }
}

#[test]
fn conflicts_do_not_shadow_independent_methods() {
    let report = inspect(
        KIND_31,
        json!({"openapi":"3.1.0","webhooks":{
        "order":{"post":{},"$ref":"#/components/pathItems/other"}
    },"components":{"pathItems":{"other":{"post":{},"put":{}}}}}),
    );
    assert_eq!(report.methods.len(), 1, "{report:?}");
    assert_eq!(report.methods[0].method, "PUT");
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(report.deferred[0].code, Code::AmbiguousReference);
}

#[test]
fn malformed_or_wrong_edition_declarations_do_not_look_absent() {
    let report = inspect(
        KIND_30,
        json!({"openapi":"3.0.4",
            "webhooks":{"future":{"post":{}}},
            "paths":{"/orders":{"post":{"callbacks":{"one":{"{$url}":{"query":{},"post":{}}},"bad":null}}}}
        }),
    );
    assert_eq!(report.declarations.len(), 2);
    assert_eq!(report.methods.len(), 1);
    assert_eq!(report.methods[0].method, "POST");
    assert_eq!(report.deferred.len(), 3, "{report:?}");
    assert!(
        report
            .deferred
            .iter()
            .all(|d| d.code == Code::InvalidDeclaration)
    );
}

#[test]
fn connect_is_discoverable_even_though_dispatch_does_not_support_it() {
    let report = inspect(
        KIND_32,
        json!({"openapi":"3.2.0",
            "paths":{"/proxy":{"additionalOperations":{"CONNECT":{"callbacks":{
                "connected":{"{$url}":{"post":{}}}
            }}}}},
            "webhooks":{
                "valid":{"additionalOperations":{"CONNECT":{}}},
                "conflict":{"$ref":"#/webhooks/valid","additionalOperations":{"CONNECT":{}}}
            }
        }),
    );
    assert_eq!(report.methods.len(), 2, "{report:?}");
    let connect = &report.methods[0];
    assert_eq!(connect.method, "CONNECT");
    assert_eq!(report.declarations[connect.declaration].name, "valid");
    let callback = &report.declarations[report.methods[1].declaration];
    assert!(
        matches!(&callback.parent,Some(Parent::Path{path,method,..}) if path=="/proxy" && method=="CONNECT")
    );
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(report.deferred[0].code, Code::AmbiguousReference);
    assert_eq!(
        report.declarations[report.deferred[0].declaration.unwrap()].name,
        "conflict"
    );
}

#[test]
fn malformed_nested_callback_map_keeps_its_enclosing_declaration() {
    let report = inspect(
        KIND_31,
        json!({"openapi":"3.1.0","webhooks":{
            "changed":{"post":{"callbacks":null}}
        }}),
    );
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(
        report.deferred[0].declaration,
        Some(report.methods[0].declaration)
    );
    assert_eq!(
        report.deferred[0].site.pointer,
        "/webhooks/changed/post/callbacks"
    );
}

#[test]
fn webhook_names_with_extension_prefix_are_not_discarded() {
    let report = inspect(
        KIND_31,
        json!({"openapi":"3.1.0","webhooks":{
        "x-inline":{"post":{}},
        "x-referenced":{"$ref":"#/components/pathItems/receive"}
    },"components":{"pathItems":{"receive":{"put":{}}}}}),
    );
    assert_eq!(report.declarations.len(), 2);
    assert_eq!(report.methods.len(), 1);
    assert_eq!(report.methods[0].method, "POST");
    assert_eq!(report.deferred.len(), 1);
    let site = &report.deferred[0];
    assert_eq!(
        report.declarations[site.declaration.unwrap()].name,
        "x-referenced"
    );
    // Client limitation. Change this to a positive PUT check once the client
    // assigns protocol context to every webhook name.
    assert_eq!(site.code, Code::WrongReferenceKind);
}

#[test]
fn repeated_failed_resolutions_charge_work_and_preserve_other_methods_when_affordable() {
    let data = source(json!({"openapi":"3.1.0",
        "webhooks":{
            "ok":{"post":{}},
            "broken":{"$ref":"#/components/pathItems/h"},
            "alsoBroken":{"$ref":"#/components/pathItems/h"}
        },
        "components":{"pathItems":{"h":{"$ref":"#/components/pathItems/missing"}}}
    }));
    let token = Cancellation::default();
    let report = OpenApi::default()
        .receivers(KIND_31, &data, &token)
        .unwrap();
    assert_eq!(report.methods.len(), 1);
    assert_eq!(report.deferred.len(), 2);
    assert_ne!(
        report.deferred[0].declaration,
        report.deferred[1].declaration
    );
    let mut options = Options::default();
    options.limits.reference_steps = 8;
    options.limits.descriptor_work = 16;
    assert_eq!(
        OpenApi::new(options)
            .unwrap()
            .receivers(KIND_31, &data, &token)
            .unwrap_err()
            .kind(),
        ErrorKind::Limit
    );
}

#[test]
fn competing_path_parameter_lists_do_not_override_each_other() {
    let report = inspect(
        KIND_31,
        json!({"openapi":"3.1.0","webhooks":{
            "one":{"post":{},"parameters":[]},
            "two":{"$ref":"#/webhooks/one","parameters":[]}
        }}),
    );
    assert_eq!(report.methods.len(), 1, "{report:?}");
    assert_eq!(report.deferred.len(), 1);
    assert_eq!(report.deferred[0].code, Code::AmbiguousReference);
    assert_eq!(
        report.declarations[report.deferred[0].declaration.unwrap()].name,
        "two"
    );
}
