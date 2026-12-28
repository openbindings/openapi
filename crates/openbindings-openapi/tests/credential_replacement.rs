//! OA31-127 checks the credential under the destination in every edition.
//! A direct field replaces its wire value under OA31-098. No live calls.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Preflight, Refusal};
use serde_json_compat::{Value, json};
const ORIGIN: &str = "https://demo.example.test";

fn document(version: &str, at: &str) -> Value {
    let old = version == "2.0";
    let mut parameter = json!({"name":"Token","in":at,"required":false});
    if old {
        parameter["type"] = json!("string");
    } else {
        parameter["schema"] = json!({"type":"string"});
    }
    let mut api = json!({
        "info":{"title":"Books","version":"1"},
        "paths":{"/books":{"get":{"parameters":[parameter],
            "responses":{"204":{"description":"Empty"}}}}},
        "security":[{"Access":[]}],
    });
    let schemes = json!({"Access":{"type":"apiKey","in":at,"name":"Token"}});
    if old {
        api["swagger"] = json!("2.0");
        api["host"] = json!("demo.example.test");
        api["schemes"] = json!(["https"]);
        api["securityDefinitions"] = schemes;
    } else {
        api["openapi"] = json!(version);
        api["servers"] = json!([{"url":ORIGIN}]);
        api["components"] = json!({"securitySchemes":schemes});
    }
    api
}

fn describe(r: &Refusal) -> Value {
    let reason = r.message().unwrap_or_default();
    assert!(!reason.contains("ProvidedMarker") && !reason.contains("HeldMarker"));
    json!({"reason":r.code(),"class":r.class().map(|c|c.as_str()),"remedy":r.remedy().kind(),"target":r.remedy().target()})
}

#[tokio::test]
async fn displaced_api_keys_still_have_to_be_strings_at_the_destination() {
    let mut rows = 0;
    for (kind, version) in [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.1"),
    ] {
        for at in ["header", "query"] {
            let src = sdk::source_data(&document(version, at), None);
            for (label, value) in [
                ("number", json!(27)),
                ("missing", json!(27)),
                ("constant", json!(27)),
                ("mapped", json!(27)),
                ("null", Value::Null),
                ("object", json!({"text":"HeldMarker"})),
                ("other-origin", json!(27)),
                ("unknown-key", json!(27)),
                ("held", json!("HeldMarker")),
                ("unsendable-header", json!(" HeldMarker ")),
                ("absent", json!("HeldMarker")),
                ("valid-constant", json!("HeldMarker")),
                ("valid-mapped", json!("HeldMarker")),
            ] {
                let seen = wire::Seen::default();
                let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
                let mut data = json!({"method":"get","path":"/books"});
                let mut input = json!({at:{"Token":"ProvidedMarker"}});
                if label == "missing" {
                    input = json!({});
                }
                if label.ends_with("constant") {
                    data["input"] = json!({at:{"Token":{"const":"ProvidedMarker"}}});
                    input = json!({});
                }
                if label.ends_with("mapped") {
                    data["input"] = json!({at:{"Token":"field"}});
                    input = json!({"field":"ProvidedMarker"});
                }
                let destination = if label == "other-origin" {
                    "https://unrelated.example.test"
                } else {
                    ORIGIN
                };
                let key = if label == "unknown-key" {
                    "Other"
                } else {
                    "Access"
                };
                let context = json!({"credentials":{destination:{key:value}}});
                let given = (label != "absent").then_some(&context);
                let request = sdk::request(kind, &src, &data, given);
                let before = match sdk::checked_preflight(&provider, &request).unwrap() {
                    Preflight::Ready => json!("ready"),
                    Preflight::Challenge(_) => json!("challenge"),
                    Preflight::Refused(r) => describe(&r),
                    _ => panic!("unexpected preflight"),
                };
                assert!(seen.borrow().is_empty());
                let (end, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
                let reason = why
                    .as_ref()
                    .and_then(|w| sdk::openapi(w).refusal().map(describe));
                let requests = seen.borrow();
                assert_eq!(requests.len(), usize::from(end.is_ok()));
                for r in requests.iter() {
                    assert!(r.method == "GET" && r.body.is_none());
                    if at == "query" {
                        assert!(
                            r.target == "https://demo.example.test/books?Token=ProvidedMarker"
                                && r.headers.is_empty()
                        );
                    } else {
                        assert!(
                            r.target == "https://demo.example.test/books"
                                && r.header("token") == Some("ProvidedMarker")
                                && r.headers.len() == 1
                        );
                    }
                }
                let case = format!("{version} {at} {label}");
                match label {
                    "number" | "missing" | "constant" | "mapped" | "null" | "object" => {
                        let refused = json!({"reason":"credential-form-invalid","class":"cannotBeSent",
                            "remedy":"context","target":"/credentials/https:~1~1demo.example.test/Access"});
                        assert_eq!(before, refused, "{case}");
                        assert_eq!(end.unwrap_err().code(), "ERR_REFUSED", "{case}");
                        assert_eq!(reason.as_ref(), Some(&refused), "{case}");
                    }
                    _ => {
                        let ask = matches!(label, "absent" | "other-origin" | "unknown-key");
                        assert_eq!(before, if ask { "challenge" } else { "ready" }, "{case}");
                        assert!(end.is_ok() && reason.is_none(), "{case}");
                    }
                }
                rows += 1;
            }
        }
    }
    assert_eq!(rows, 104);
}

/// OA31-098 gives an absent shared parameter the elected group's value.
/// Its header checks are the parameter's. The edit is to what supplied it.
#[tokio::test]
async fn a_bad_prepared_header_points_to_its_actual_supplier() {
    const BAD: &str = "HeldMarkeré";
    const AT: &str = "/credentials/https:~1~1demo.example.test";
    let mut failures = Vec::new();
    for (kind, version) in [
        (KIND_20, "2.0"),
        (KIND_30, "3.0.4"),
        (KIND_31, "3.1.2"),
        (KIND_32, "3.2.1"),
    ] {
        let mut api = document(version, "header");
        let definitions = if version == "2.0" {
            &mut api["securityDefinitions"]
        } else {
            &mut api["components"]["securitySchemes"]
        };
        definitions["Other"] = json!({"type":"apiKey","in":"header","name":"tOkEn"});
        api["security"] = json!([{"Access":[],"Other":[]}]);
        let source = sdk::source_data(&api, None);
        for (tag, credentials, target) in [
            ("first", json!({"Access":BAD}), format!("{AT}/Access")),
            ("second", json!({"Other":BAD}), format!("{AT}/Other")),
            ("both", json!({"Access":BAD,"Other":BAD}), AT.to_owned()),
        ] {
            for mapped in [false, true] {
                let mut data = json!({"method":"get","path":"/books"});
                if mapped {
                    data["input"] = json!({"header":{"Token":"unused"}});
                }
                let context = json!({"credentials":{ORIGIN:credentials}});
                let provider = OpenApi::default().with_transport(wire::no_host());
                let req = sdk::request(kind, &source, &data, Some(&context));
                let (end, why) = sdk::diagnosed(&provider, req, &["{}"]).await;
                assert_eq!(end.unwrap_err().code(), "ERR_REFUSED");
                let d = why.unwrap();
                let r = sdk::openapi(&d).refusal().unwrap();
                let observed = describe(r);
                let wanted = json!({"reason":"parameter-value-unsendable","class":"cannotBeSent","remedy":"context","target":target});
                if observed != wanted {
                    failures.push(format!("{version} {tag} mapped={mapped}: {observed}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "wrong supplier: {failures:#?}");
}
