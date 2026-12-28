//! A shared key supplies the parameter's logical value (OA31-098). Inspect
//! what actually reaches the host and what a caller can still change.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi, Preflight};
use serde_json_compat::{Value, json};

const ORIGIN: &str = "https://example.test";
const PAIR: &str = "/credentials/https:~1~1example.test";

fn document(version: &str) -> Value {
    json!({
     "openapi":version,"info":{"title":"Shared header","version":"1"},
     "servers":[{"url":ORIGIN}],
     "paths":{"/list":{"get":{
        "parameters":[{"in":"header","name":"Token","content":{"application/json":{"schema":{"type":"string"}}}}],
        "responses":{"204":{"description":"Empty"}}
     }}},
     "components":{"securitySchemes":{
        "A":{"type":"apiKey","in":"query","name":"q"},
        "H":{"type":"apiKey","in":"header","name":"token"},
        "Other":{"type":"apiKey","in":"header","name":"TOKEN"}
     }},
     "security":[{"A":[],"H":[],"Other":[]}]
    })
}

enum Outcome<'a> {
    Sent(Option<&'a str>),
    Refused(&'a str, &'a str),
    Ask,
}

async fn check(doc: &Value, keys: Value, input: Value, expected: Outcome<'_>) {
    check_election(doc, keys, input, None, expected).await;
}

async fn check_election(
    doc: &Value,
    keys: Value,
    input: Value,
    election: Option<Value>,
    expected: Outcome<'_>,
) {
    let kind = match doc["openapi"].as_str().unwrap() {
        "3.0.4" => KIND_30,
        "3.1.2" => KIND_31,
        "3.2.1" => KIND_32,
        _ => unreachable!(),
    };
    let mut ctx =
        json!({"credentials":{(ORIGIN):keys,"https://elsewhere.test":{"A":"away","H":"wrong"}}});
    if let Some(names) = election {
        ctx["security"] = names;
    }
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let req = sdk::request(
        kind,
        &sdk::source_data(doc, None),
        &json!({"method":"get","path":"/list"}),
        Some(&ctx),
    );
    // The input might still supply Token, even if held values disagree.
    assert!(matches!(
        sdk::checked_preflight(&provider, &req),
        Ok(Preflight::Ready | Preflight::Challenge(_))
    ));
    assert!(seen.borrow().is_empty());
    let (result, diag) = sdk::diagnosed(&provider, req, &[&input.to_string()]).await;
    let calls = seen.borrow();
    match expected {
        Outcome::Sent(token) => {
            assert!(result.is_ok_and(|values| values.is_empty()));
            assert_eq!(calls.len(), 1);
            let w = &calls[0];
            assert!(
                w.method == "GET"
                    && w.target == "https://example.test/list?q=page"
                    && w.body.is_none()
            );
            assert!(w.headers.len() == usize::from(token.is_some()) && w.header("token") == token);
        }
        Outcome::Refused(reason, pointer) => {
            assert!(calls.is_empty());
            let err = result.unwrap_err();
            assert_eq!(err.code(), "ERR_REFUSED");
            assert!(err.data().is_none());
            let diag = diag.unwrap();
            let r = sdk::openapi(&diag).refusal().unwrap();
            assert_eq!(r.code(), reason);
            assert_eq!(r.remedy().kind(), "context");
            assert_eq!(r.remedy().target(), pointer);
            let message = r.message().unwrap();
            for private in ["held-one", "held-two", "wrong"] {
                assert!(!message.contains(private));
            }
            if reason == "credential-unsendable"
                && doc["paths"]["/list"]["get"]["parameters"][0]["content"]
                    .get("application/json")
                    .is_some()
            {
                assert!(message.contains("OA31-071") && !message.contains("OA31-101"));
            }
        }
        Outcome::Ask => {
            assert!(calls.is_empty());
            let challenge = sdk::challenge(&result.unwrap_err());
            let offered = sdk::alternatives(&challenge);
            assert!(offered.iter().any(|a| sdk::selected(a) == ["A"]));
        }
    }
}

#[tokio::test]
async fn an_elected_key_uses_the_declared_json_writer() {
    for version in ["3.0.4", "3.1.2", "3.2.1"] {
        let doc = document(version);
        let encoded = Outcome::Sent(Some(r#"" held-one\r\n\"end\"\t""#));
        check(
            &doc,
            json!({"A":"page","H":" held-one\r\n\"end\"\t"}),
            json!({}),
            encoded,
        )
        .await;
    }
}

#[tokio::test]
async fn a_line_break_is_still_invalid_in_a_plain_header() {
    let mut doc = document("3.1.2");
    doc["paths"]["/list"]["get"]["parameters"][0] =
        json!({"in":"header","name":"Token","schema":{"type":"string"}});
    check(
        &doc,
        json!({"A":"page","H":"held-one\n"}),
        json!({}),
        Outcome::Refused(
            "credential-unsendable",
            "/credentials/https:~1~1example.test/H",
        ),
    )
    .await;
}

#[tokio::test]
async fn explain_the_resulting_json_field_when_it_cannot_be_sent() {
    check(
        &document("3.1.2"),
        json!({"A":"page","H":"held-one\u{7f}"}),
        json!({}),
        Outcome::Refused(
            "credential-unsendable",
            "/credentials/https:~1~1example.test/H",
        ),
    )
    .await;
}

#[tokio::test]
async fn a_json_field_refused_before_preparation_names_the_equal_elected_suppliers() {
    let mut doc = document("3.1.2");
    let bad = "held-one\u{7f}";
    let keys = json!({"A":"page","H":bad,"Other":bad});
    check(
        &doc,
        keys.clone(),
        json!({}),
        Outcome::Refused("credential-unsendable", PAIR),
    )
    .await;
    // Repairing one alias alone still leaves the field unsendable.
    check(
        &doc,
        json!({"A":"page","H":"fixed","Other":bad}),
        json!({}),
        Outcome::Refused(
            "credential-unsendable",
            "/credentials/https:~1~1example.test/Other",
        ),
    )
    .await;
    check(
        &doc,
        json!({"A":"page","H":"fixed","Other":"fixed"}),
        json!({}),
        Outcome::Sent(Some(r#""fixed""#)),
    )
    .await;
    // The same aliases in separate alternatives do not contribute together.
    doc["security"] = json!([{"A":[],"H":[]},{"A":[],"Other":[]}]);
    check_election(
        &doc,
        keys,
        json!({}),
        Some(json!(["A", "H"])),
        Outcome::Refused(
            "credential-unsendable",
            "/credentials/https:~1~1example.test/H",
        ),
    )
    .await;
}

#[tokio::test]
async fn a_missing_query_value_cannot_correct_a_known_header() {
    let doc = document("3.1.2");
    check(
        &doc,
        json!({"Other":"held-oneé"}),
        json!({}),
        Outcome::Refused(
            "parameter-value-unsendable",
            "/credentials/https:~1~1example.test/Other",
        ),
    )
    .await;
    check(
        &doc,
        json!({"H":"held-oneé","Other":"held-oneé"}),
        json!({}),
        Outcome::Refused("parameter-value-unsendable", PAIR),
    )
    .await;
}

#[tokio::test]
async fn a_missing_query_value_cannot_reconcile_two_credentials() {
    let doc = document("3.1.2");
    for keys in [
        json!({"H":"held-one","Other":"held-two"}),
        json!({"H":"held-one","Other":"held-two","A":"page"}),
    ] {
        check(
            &doc,
            keys,
            json!({}),
            Outcome::Refused("credential-collision", "/credentials"),
        )
        .await;
    }
}

#[tokio::test]
async fn a_supplied_parameter_replaces_the_whole_group() {
    let doc = document("3.1.2");
    let keys = json!({"A":"page","H":"held-one","Other":"held-two"});
    check(
        &doc,
        keys.clone(),
        json!({"header":{"TOKEN":"direct"}}),
        Outcome::Sent(Some("\"direct\"")),
    )
    .await;
    check(
        &doc,
        keys,
        json!({"header":{"token":null}}),
        Outcome::Sent(Some("null")),
    )
    .await;
}

#[tokio::test]
async fn an_alternative_can_omit_the_optional_header() {
    let mut doc = document("3.1.2");
    doc["security"]
        .as_array_mut()
        .unwrap()
        .push(json!({"A":[]}));
    check(
        &doc,
        json!({"H":"held-one","Other":"held-two"}),
        json!({}),
        Outcome::Ask,
    )
    .await;
    check_election(
        &doc,
        json!({"H":"held-one","Other":"held-two","A":"page"}),
        json!({}),
        Some(json!(["A"])),
        Outcome::Sent(None),
    )
    .await;
}

// A URI used as a scheme name is the lookup key. Only a display form
// belongs in the refusal, including when another field is missing.
#[tokio::test]
async fn a_collision_never_quotes_the_query_value_of_a_scheme_name() {
    let name = "https://user:sample315@docs.example.test/key?item=hidden619#header";
    let mut doc = document("3.1.2");
    let schemes = doc["components"]["securitySchemes"]
        .as_object_mut()
        .unwrap();
    let key = schemes.remove("Other").unwrap();
    schemes.insert(name.to_owned(), key);
    doc["security"] = json!([{"A":[],"H":[],(name):[]}]);
    for added in [true, false] {
        let mut keys = json!({"H":"held-one",(name):"held-two"});
        if added {
            keys["A"] = json!("page");
        }
        let ctx = json!({"security":["H","A",name],"credentials":{(ORIGIN):keys}});
        let seen = wire::Seen::default();
        let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
        let req = sdk::request(
            KIND_31,
            &sdk::source_data(&doc, None),
            &json!({"method":"get","path":"/list"}),
            Some(&ctx),
        );
        let (result, diag) = sdk::diagnosed(&provider, req, &["{}"]).await;
        assert!(seen.borrow().is_empty());
        assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        let diag = diag.unwrap();
        let r = sdk::openapi(&diag).refusal().unwrap();
        assert_eq!(r.code(), "credential-collision");
        let message = r.message().unwrap();
        for private in ["sample315", "hidden619", "held-one", "held-two"] {
            assert!(!message.contains(private), "private value in refusal");
        }
        assert!(message.contains("https://docs.example.test/key?item=<masked>#header"));
    }
}
