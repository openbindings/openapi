//! Literal acceptance cases for authenticated calls: every scheme of an alternative,
//! challenges and new attempts, server choice and the origin credentials are keyed by,
//! supplied resources, context members the kinds do not define, the pull report,
//! incomplete delivery and the context limit.
use crate::{Source, conformant, event, pull};
use crate::{
    auth::*,
    wire_json::{Value, json},
};
use dynamic_openapi_client::{
    Cancellation, Header,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, CancellationToken, OutputEvent};
use openbindings_openapi::{OpenApi, Options, ResourceInput};
use openbindings_source_pull::PullResult;
use std::{rc::Rc, sync::Arc};

fn header(seen: &Seen, name: &str, expected: &str) {
    let wires = seen.wires.borrow();
    let values: Vec<_> = wires.last().unwrap()["headers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v[0] == name)
        .collect();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0][1], expected);
}
/// The credential names an alternative asks for under `origin`.
fn names_under(alternative: &Value, origin: &str) -> Vec<String> {
    alternative["properties"]["credentials"]["properties"][origin]["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_owned())
        .collect()
}
fn reset(seen: &Seen) {
    seen.calls.set(0);
    seen.wires.borrow_mut().clear();
}
/// Pull `src` into a document holding only it, as `api`.
async fn authored(src: &Source) -> (String, PullResult) {
    let (result, document) = pull(&OpenApi::default(), src.alone("api"), "api").await;
    (document.value().text().to_owned(), result)
}
/// Whether the pull's addition for the target at `path` and `method` discloses a loss.
fn lossy(saved: &str, result: &PullResult, path: &str, method: &str) -> bool {
    let key = offered(&conformant(saved), path, method).expect("the target is offered");
    result
        .report()
        .added()
        .find(|added| added.binding().as_str() == Some(key.as_str()))
        .unwrap()
        .lossy()
        .is_some()
}
pub async fn suite(v30: bool) {
    let (kind, text, _, variants) = edition(v30);
    let variants: Value = crate::wire_json::from_str(variants).unwrap();
    let src = source(kind, text);
    let seen = Rc::new(Seen::default());
    let provider = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));

    // Every scheme of an alternative is needed, in any order; two keys reach their own fields.
    for (s, path, method, names, input) in [
        (
            src.clone(),
            "/combined",
            "post",
            vec!["ServiceToken", "PartnerKey"],
            r#"{"body":null}"#,
        ),
        (
            source(kind, &variants["two-keys"].to_string()),
            "/items",
            "get",
            vec!["PartnerKey", "SecondKey"],
            "{}",
        ),
    ] {
        for ordered in [names.clone(), names.iter().rev().copied().collect()] {
            reset(&seen);
            assert_eq!(
                binding_call(
                    &provider,
                    &s,
                    path,
                    method,
                    Some(&value(context(&ordered))),
                    &[input]
                )
                .await
                .unwrap(),
                [OUTPUT]
            );
            assert_eq!(seen.calls.get(), 1);
            header(&seen, "x-partner-key", "fixture-key-A");
            header(
                &seen,
                if names.contains(&"ServiceToken") {
                    "authorization"
                } else {
                    "x-second-key"
                },
                if names.contains(&"ServiceToken") {
                    "Bearer fixture-bearer-A"
                } else {
                    "fixture-key-A"
                },
            );
        }
        for name in &names {
            let mut c = context(&names);
            c["credentials"][ORIGIN]
                .as_object_mut()
                .unwrap()
                .remove(*name);
            reset(&seen);
            let e = binding_call(&provider, &s, path, method, Some(&value(c)), &[input])
                .await
                .unwrap_err();
            assert_eq!(e.code(), "CONTEXT_REQUIRED");
            assert_eq!(seen.calls.get(), 0);
            assert!(seen.wires.borrow().is_empty());
        }
    }
    // An alternative is chosen by its schemes, wherever the description lists it.
    for s in [&src, &source(kind, &variants["reordered"].to_string())] {
        reset(&seen);
        let path = if std::ptr::eq(s, &src) {
            "/choice"
        } else {
            "/items"
        };
        binding_call(
            &provider,
            s,
            path,
            "get",
            Some(&value(context(&["ServiceToken"]))),
            &["{}"],
        )
        .await
        .unwrap();
        header(&seen, "authorization", "Bearer fixture-bearer-A");
        assert_eq!(seen.calls.get(), 1);
    }
    reset(&seen);
    let mut both = context(&["ServiceToken", "PartnerKey"]);
    both.as_object_mut().unwrap().remove("security");
    assert_eq!(
        binding_call(
            &provider,
            &src,
            "/choice",
            "get",
            Some(&value(both)),
            &["{}"]
        )
        .await
        .unwrap_err()
        .code(),
        "CONTEXT_REQUIRED"
    );
    assert_eq!(seen.calls.get(), 0);

    // A challenge names what is missing; a deliberate new attempt leaves the old call terminal.
    let failed = provider
        .invoke(
            request(&src, "/items", "get", None),
            CancellationToken::new(),
        )
        .unwrap();
    let control = failed.control();
    let (mut input, mut failed) = failed.split();
    input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
    input.close();
    let Some(OutputEvent::Error(e)) = event(&mut failed).await else {
        panic!("the call is challenged");
    };
    let asked = alternatives(&challenge(&e));
    assert!(asked_credentials(&asked[0]).contains(&"ServiceToken".to_owned()));
    let secret =
        &asked[0]["properties"]["credentials"]["properties"][ORIGIN]["properties"]["ServiceToken"];
    assert_eq!(secret["writeOnly"], true);
    assert_eq!(seen.calls.get(), 0);
    assert!(failed.next().await.is_none());
    binding_call(
        &provider,
        &src,
        "/items",
        "get",
        Some(&value(context(&["ServiceToken"]))),
        &["{}"],
    )
    .await
    .unwrap();
    assert_eq!(seen.calls.get(), 1);
    assert!(failed.next().await.is_none());
    assert_eq!(
        control.outcome().unwrap().unwrap_err().code(),
        "CONTEXT_REQUIRED"
    );

    // A chosen server's credentials are keyed by its own origin, never another server's.
    let two = source(kind, &variants["two-servers"].to_string());
    reset(&seen);
    let e = binding_call(&provider, &two, "/items", "get", None, &["{}"])
        .await
        .unwrap_err();
    assert_eq!(e.code(), "CONTEXT_REQUIRED");
    assert_eq!(seen.calls.get(), 0);
    // The server is chosen first; no credential is asked for yet.
    assert!(!e.to_json().unwrap().text().contains("\"credentials\""));
    let mut c = context(&["ServiceToken"]);
    c["server"] = json!({"url": "https://api.example.test"});
    binding_call(
        &provider,
        &two,
        "/items",
        "get",
        Some(&value(c.clone())),
        &["{}"],
    )
    .await
    .unwrap();
    assert_eq!(
        seen.wires.borrow()[0]["target"],
        "https://api.example.test/items"
    );
    // The credential for the first server's origin is not the second's: it is asked for.
    c["server"] = json!({"url": "https://second.example.test"});
    reset(&seen);
    let e = binding_call(
        &provider,
        &two,
        "/items",
        "get",
        Some(&value(c.clone())),
        &["{}"],
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), "CONTEXT_REQUIRED");
    assert!(!e.to_json().unwrap().text().contains("fixture-bearer"));
    assert_eq!(seen.calls.get(), 0);
    let selected_only = value(json!({"server":{"url":"https://second.example.test"}}));
    let e = binding_call(
        &provider,
        &two,
        "/items",
        "get",
        Some(&selected_only),
        &["{}"],
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), "CONTEXT_REQUIRED");
    assert_eq!(seen.calls.get(), 0);
    let asked = &alternatives(&challenge(&e))[0];
    assert_eq!(
        names_under(asked, "https://second.example.test"),
        ["ServiceToken"]
    );
    c["credentials"] = json!({"https://second.example.test": {"ServiceToken": "fixture-bearer-A"}});
    binding_call(&provider, &two, "/items", "get", Some(&value(c)), &["{}"])
        .await
        .unwrap();
    assert_eq!(seen.calls.get(), 1);
    assert_eq!(
        seen.wires.borrow()[0]["target"],
        "https://second.example.test/items"
    );
    header(&seen, "authorization", "Bearer fixture-bearer-A");

    // Alternating kinds and sources through one provider sends each call's own credential.
    for (index, (other, token)) in [
        (v30, "fixture-bearer-A"),
        (!v30, "fixture-bearer-B"),
        (v30, "fixture-bearer-C"),
    ]
    .into_iter()
    .enumerate()
    {
        let (k, t, _, _) = edition(other);
        let mut d: Value = crate::wire_json::from_str(t).unwrap();
        d["info"]["title"] = json!(format!("public-source-{index}"));
        let s = source(k, &d.to_string());
        let mut c = context(&["ServiceToken"]);
        c["credentials"][ORIGIN]["ServiceToken"] = json!(token);
        reset(&seen);
        binding_call(&provider, &s, "/items", "get", Some(&value(c)), &["{}"])
            .await
            .unwrap();
        header(&seen, "authorization", &format!("Bearer {token}"));
        assert_eq!(seen.calls.get(), 1);
        assert_eq!(
            binding_call(&provider, &s, "/items", "get", None, &["{}"])
                .await
                .unwrap_err()
                .code(),
            "CONTEXT_REQUIRED"
        );
        assert_eq!(seen.calls.get(), 1);
    }

    // A supplied resource of the other edition, or an ambiguous mounted Path Item, refuses
    // before any request.
    for ambiguous in [false, true] {
        let mut d = variants["references"].clone();
        let parts = if v30 {
            include_str!("auth-fixtures/parts-3.0.4.json")
        } else {
            include_str!("auth-fixtures/parts-3.1.2.json")
        };
        let mut parts: Value = crate::wire_json::from_str(parts).unwrap();
        if ambiguous {
            d["paths"]["/items"]["get"] = json!({"security":[],"responses":{"200":{"description":"conflicting local operation"}}});
        } else {
            parts["openapi"] = json!(if v30 { "3.1.2" } else { "3.0.4" });
        }
        let mut options = Options::default();
        options.resources.push(
            ResourceInput::at(
                "https://source.example.test/parts.json",
                parts.to_string().as_bytes(),
            )
            .unwrap(),
        );
        let p = OpenApi::new(options)
            .unwrap()
            .with_transport(host(seen.clone(), 200, OUTPUT));
        reset(&seen);
        assert_eq!(
            binding_call(
                p,
                &source(kind, &d.to_string()),
                "/items",
                "get",
                Some(&value(context(&["ServiceToken"]))),
                &["{}"]
            )
            .await
            .unwrap_err()
            .code(),
            "ERR_REFUSED"
        );
        assert_eq!(seen.calls.get(), 0);
    }

    // Role names in an API-key requirement never change the request in OpenAPI 3.1, so the
    // target is offered and sends its key; OpenAPI 3.0 allows such a list only for OAuth and
    // OpenID Connect, so there it leaves the target unsupported.
    let mut d: Value = crate::wire_json::from_str(text).unwrap();
    d["paths"]["/items/new"]["post"]["security"] = json!([{"PartnerKey":["writer"]}]);
    let (requirement_saved, requirement_report) = authored(&source(kind, &d.to_string())).await;
    let unsupported = omitted(&requirement_report).contains(&(
        "/paths/~1items~1new/post".to_owned(),
        "implementation-unsupported".to_owned(),
    ));
    assert_eq!(unsupported, v30);
    assert_eq!(
        offered(&conformant(&requirement_saved), "/items/new", "post").is_none(),
        v30
    );
    reset(&seen);
    let result = binding_call(
        &provider,
        &source(kind, &d.to_string()),
        "/items/new",
        "post",
        Some(&value(context(&["PartnerKey"]))),
        &[r#"{"body":null}"#],
    )
    .await;
    if v30 {
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        assert_eq!(seen.calls.get(), 0);
    } else {
        assert_eq!(result.unwrap(), [OUTPUT]);
        assert_eq!(seen.calls.get(), 1);
        header(&seen, "x-partner-key", "fixture-key-A");
    }
    // A member the kinds do not define supplies no credential.
    for (alias, supplied) in [
        ("apiKey", json!("fixture-conflicting-key")),
        ("apiKeys", json!({"PartnerKey":"fixture-conflicting-key"})),
    ] {
        let mut c = context(&["PartnerKey"]);
        c[alias] = supplied;
        reset(&seen);
        assert_eq!(
            binding_call(
                &provider,
                &src,
                "/items/new",
                "post",
                Some(&value(c)),
                &[r#"{"body":null}"#]
            )
            .await
            .unwrap(),
            [OUTPUT]
        );
        assert_eq!(seen.calls.get(), 1);
        header(&seen, "x-partner-key", "fixture-key-A");
    }

    // A pull adds to the document and keeps the source entry, opaque members included;
    // the description's schemas are carried whole, and no credential appears anywhere.
    let mut preserved = src.clone();
    preserved.extensions.insert(
        "x-authoring-style".into(),
        value(json!({"n":9007199254740993u64,"label":"雪"})),
    );
    let (saved, report) = authored(&preserved).await;
    let draft = conformant(&saved);
    let output_source = draft.source("api").unwrap();
    assert_eq!(output_source.data().unwrap().text(), preserved.data.text());
    assert_eq!(
        output_source
            .value()
            .get("x-authoring-style")
            .unwrap()
            .text(),
        preserved.extensions["x-authoring-style"].text()
    );
    for (path, method) in [("/combined", "post"), ("/choice", "get")] {
        assert!(!lossy(&saved, &report, path, method), "{path}");
    }
    let report_text = report.value().value().text().to_owned();
    for output in [saved.as_str(), report_text.as_str()] {
        assert!(!output.contains("fixture-bearer-"));
        assert!(!output.contains("fixture-key-"));
    }
    let mut no_schema: Value = crate::wire_json::from_str(text).unwrap();
    no_schema["paths"]["/items"]["get"]["responses"]["200"]["content"]["application/json"]
        .as_object_mut()
        .unwrap()
        .remove("schema");
    let (no_schema_saved, no_schema_report) = authored(&source(kind, &no_schema.to_string())).await;
    assert!(!lossy(&no_schema_saved, &no_schema_report, "/items", "get"));
    // A schema behind a reference no supplied resource resolves is disclosed as lost.
    let mut unresolved = no_schema;
    unresolved["paths"]["/items"]["get"]["responses"]["200"]["content"]["application/json"]["schema"] =
        json!({"$ref": "https://schemas.example.invalid/item.json"});
    let (unresolved_saved, unresolved_report) =
        authored(&source(kind, &unresolved.to_string())).await;
    assert!(lossy(
        &unresolved_saved,
        &unresolved_report,
        "/items",
        "get"
    ));

    // Valid JSON in a truncated body still completes unsuccessfully.
    let count = seen.clone();
    let p =
        OpenApi::default().with_transport(move |request: PreparedRequest, cancel: Cancellation| {
            let count = count.clone();
            async move {
                count.calls.set(count.calls.get() + 1);
                request
                    .invoke(cancel, &HostCapabilities::programmable(), |_, _| async {
                        let mut response = ResponseInput::new(
                            200,
                            vec![Header::new("content-type", "application/json")],
                            Arc::from(OUTPUT.as_bytes()),
                            BodyState::Truncated,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            upload: UploadState::Complete,
                            response: Some(response),
                            error_detail: None,
                        }
                    })
                    .await
            }
        });
    reset(&seen);
    assert_eq!(
        binding_call(
            p,
            &src,
            "/items",
            "get",
            Some(&value(context(&["ServiceToken"]))),
            &["{}"]
        )
        .await
        .unwrap_err()
        .code(),
        "ERR_EXECUTION_FAILED"
    );
    assert_eq!(seen.calls.get(), 1);

    // A large credential fits the encoded context limit exactly; one more byte refuses.
    let mut c = context(&["PartnerKey"]);
    c["credentials"][ORIGIN]["PartnerKey"] = json!("");
    let overhead = value(c.clone()).bytes().len();
    for extra in [0, 1] {
        c["credentials"][ORIGIN]["PartnerKey"] = json!("a".repeat(65536 - overhead + extra));
        let c = value(c.clone());
        assert_eq!(c.bytes().len(), 65536 + extra);
        reset(&seen);
        let outcome = binding_call(
            &provider,
            &src,
            "/items/new",
            "post",
            Some(&c),
            &[r#"{"body":null}"#],
        )
        .await;
        if extra == 0 {
            assert_eq!(outcome.unwrap(), [OUTPUT]);
        } else {
            assert_eq!(outcome.unwrap_err().code(), "ERR_REFUSED");
        }
        assert_eq!(seen.calls.get(), usize::from(extra == 0));
    }
}
