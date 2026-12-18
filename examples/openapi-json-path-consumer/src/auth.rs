//! Authenticated calls shared by native and local Wasm qualification: security
//! alternatives, credentials keyed by the destination's canonical origin, challenges,
//! server choice and context bounds.
use crate::wire_json::{Value, json};
use crate::{Source, call, conformant, drive, event, invoker, pull};
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::{Edit, JsonValue};
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, CanActOnKind, CancellationToken, CarrierErrorKind, Context,
    InvocationError, OutputEvent,
};
use openbindings_openapi::{CODE_RESPONSE, CODE_STATUS, OpenApi, Options};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
pub const OUTPUT: &str = r#"{"ok":true,"n":9007199254740993,"label":"雪"}"#;
/// The canonical origin of the fixtures' one server, which keys their credentials.
pub const ORIGIN: &str = "https://api.example.test";
pub fn value(v: Value) -> JsonValue {
    JsonValue::parse(v.to_string()).unwrap()
}
pub fn edition(v30: bool) -> (&'static str, &'static str, &'static str, &'static str) {
    if v30 {
        (
            openbindings_openapi::KIND_30,
            include_str!("auth-fixtures/service-3.0.4.json"),
            include_str!("auth-fixtures/manual-3.0.4.obi.json"),
            include_str!("auth-fixtures/variants-3.0.4.json"),
        )
    } else {
        (
            openbindings_openapi::KIND_31,
            include_str!("auth-fixtures/service-3.1.2.json"),
            include_str!("auth-fixtures/manual-3.1.2.obi.json"),
            include_str!("auth-fixtures/variants-3.1.2.json"),
        )
    }
}
pub fn source(kind: &str, text: &str) -> Source {
    Source {
        kind: kind.into(),
        data: value(json!({"document":text,"location":"https://source.example.test/service.json"})),
        extensions: Default::default(),
    }
}
/// The challenge a `CONTEXT_REQUIRED` error carries, as plain JSON.
pub fn challenge(error: &InvocationError) -> Value {
    assert_eq!(error.code(), "CONTEXT_REQUIRED");
    crate::wire_json::from_str(&error.data().unwrap().text()).unwrap()
}
/// Each alternative a challenge offers: its `oneOf` branches, or its one schema.
pub fn alternatives(challenge: &Value) -> Vec<Value> {
    let schema = &challenge["schema"];
    match schema.get("oneOf") {
        Some(branches) => branches.as_array().unwrap().clone(),
        None => vec![schema.clone()],
    }
}
/// The credential names an alternative asks for, under the fixtures' origin.
pub fn asked_credentials(alternative: &Value) -> Vec<String> {
    names(&alternative["properties"]["credentials"]["properties"][ORIGIN]["required"])
}
fn names(list: &Value) -> Vec<String> {
    list.as_array()
        .map(|names| {
            names
                .iter()
                .map(|n| n.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}
/// The SDK admits no context that repeats a member name, so no attempt can carry one.
pub fn unadmitted(text: &str) {
    assert!(matches!(
        Context::try_from(JsonValue::parse(text).unwrap()),
        Err(error) if error.kind() == CarrierErrorKind::DuplicateMember
    ));
}
/// A context choosing the alternative of exactly these schemes, with a credential for each
/// under the fixtures' origin.
pub fn context(names: &[&str]) -> Value {
    let mut credentials = crate::wire_json::Map::new();
    for n in names {
        credentials.insert(
            (*n).into(),
            json!(if *n == "ServiceToken" {
                "fixture-bearer-A"
            } else {
                "fixture-key-A"
            }),
        );
    }
    json!({"security":names,"credentials":{ORIGIN:credentials}})
}
#[derive(Default)]
pub struct Seen {
    pub calls: Cell<usize>,
    pub wires: RefCell<Vec<Value>>,
}
pub fn host(
    seen: Rc<Seen>,
    status: u16,
    body: &str,
) -> impl Fn(PreparedRequest, Cancellation) -> std::pin::Pin<Box<dyn Future<Output = Outcome>>> {
    let body = body.to_owned();
    move |request, cancel| {
        let seen = seen.clone();
        let body = body.clone();
        Box::pin(async move {
            // Count adapter-to-host entry too, including a client-side dispatch refusal.
            seen.calls.set(seen.calls.get() + 1);
            request.invoke(cancel,&HostCapabilities::programmable(),move |wire,_|async move{
            seen.wires.borrow_mut().push(json!({"target":wire.target(),"headers":wire.headers().iter().map(|h|(h.name().to_lowercase(),String::from_utf8(h.value().to_vec()).unwrap())).collect::<Vec<_>>(),"body":wire.body().map(AsRef::as_ref).map(|b|String::from_utf8(b.to_vec()).unwrap())}));
            let mut response=ResponseInput::new(status,vec![Header::new("content-type","application/json")],Arc::from(body.as_bytes()), BodyState::Complete, Provenance::Wire);response.header_delivery=HeaderDelivery::Complete;
            TransportResult{upload:UploadState::Complete,response:Some(response),error_detail:None}
        }).await
        })
    }
}
/// The request for the binding of `src` at `path` and `method`, with optional context.
pub fn request(
    src: &Source,
    path: &str,
    method: &str,
    context: Option<&JsonValue>,
) -> openbindings_invocation::BindingRequest {
    let request = src.request(&value(json!({"path":path,"method":method})));
    match context {
        Some(context) => request.with_context(crate::context(context)),
        None => request,
    }
}
pub async fn binding_call<P: BindingInvoker>(
    p: P,
    src: &Source,
    path: &str,
    method: &str,
    context: Option<&JsonValue>,
    inputs: &[&str],
) -> Result<Vec<String>, InvocationError> {
    let call = p
        .invoke(
            request(src, path, method, context),
            CancellationToken::new(),
        )
        .expect("admitted request");
    let inputs = inputs
        .iter()
        .map(|v| JsonValue::parse(v).unwrap())
        .collect();
    let (values, outcome) = drive(call, inputs).await;
    if outcome.is_err() {
        assert!(values.is_empty());
    }
    outcome.map(|()| values.iter().map(|v| v.text().into_owned()).collect())
}
pub async fn operation_call<P: BindingInvoker + CanActOnKind>(
    p: P,
    saved: &str,
    key: &str,
    context: &JsonValue,
    input: &str,
) -> Result<Vec<String>, InvocationError> {
    let invoker = invoker(saved, p);
    let request = invoker.operation(key).with_context(crate::context(context));
    call(&invoker, request, input)
        .await
        .map(|value| value.into_iter().collect())
}
/// The added binding's key for the target at `path` and `method`, if the pull offers it.
pub fn offered(
    document: &openbindings::ConformantDocument,
    path: &str,
    method: &str,
) -> Option<String> {
    document.bindings()?.into_iter().find_map(|b| {
        let data = b.data()?;
        (data.get("path")?.as_str().as_deref() == Some(path)
            && data.get("method")?.as_str().as_deref() == Some(method))
        .then(|| b.key().to_owned())
    })
}
/// Each omitted target's pointer and status, from the pull report.
pub fn omitted(result: &openbindings_source_pull::PullResult) -> Vec<(String, String)> {
    let report: Value = crate::wire_json::from_str(&result.value().value().text()).unwrap();
    report["report"]["omitted"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            (
                e["details"]["target"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                e["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}
fn assert_wire(seen: &Seen, row: &Value) {
    assert_eq!(seen.calls.get(), 1);
    let wires = seen.wires.borrow();
    assert_eq!(wires.len(), 1);
    let w = &wires[0];
    assert_eq!(
        w["target"],
        format!("https://api.example.test{}", row["path"].as_str().unwrap())
    );
    assert_eq!(w["body"], row["bodyText"]);
    let h = w["headers"].as_array().unwrap();
    for name in ["authorization", "x-partner-key", "x-second-key"] {
        let matches: Vec<_> = h.iter().filter(|x| x[0] == name).collect();
        let expected = row["authHeaders"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v);
        assert_eq!(matches.len(), usize::from(expected.is_some()));
        if let Some(expected) = expected {
            assert_eq!(&matches[0][1], expected);
        }
    }
}
pub async fn suite(v30: bool) {
    let (kind, text, manual, variants) = edition(v30);
    let src = source(kind, text);
    let oracle: Value =
        crate::wire_json::from_str(include_str!("auth-fixtures/wire-oracle.json")).unwrap();
    let (result, generated) = pull(&OpenApi::default(), src.alone("api"), "api").await;
    // Seven targets: six offered, one this implementation cannot represent.
    assert_eq!(result.report().added().len() + omitted(&result).len(), 7);
    assert_eq!(generated.operations().len(), 6);
    // Rename operations and their binding references in one batch; keep all other bytes.
    let mut operations = std::collections::BTreeMap::new();
    let mut edits = Vec::new();
    for (index, binding) in generated.bindings().unwrap().into_iter().enumerate() {
        let new = format!("renamed_{index}");
        let operation = generated
            .value()
            .get("operations")
            .unwrap()
            .get(&binding.operation_key())
            .unwrap()
            .to_owned();
        operations.insert(new.clone(), operation);
        edits.push(Edit::set(
            &["bindings", binding.key(), "operation"],
            JsonValue::string(&new).unwrap(),
        ));
    }
    edits.push(Edit::set(
        &["operations"],
        JsonValue::from_serializable(&operations).unwrap(),
    ));
    let saved = generated
        .document()
        .edit(&edits)
        .unwrap()
        .value()
        .text()
        .into_owned();
    for row in oracle["requests"].as_array().unwrap() {
        let names: Vec<_> = row["securitySchemes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        let mut c = context(&names);
        c["credentials"] = json!({ORIGIN: row["credentials"]});
        let c = value(c);
        let path = row["path"].as_str().unwrap();
        let method = row["method"].as_str().unwrap().to_lowercase();
        let input = row["inputText"].as_str().unwrap();
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        assert_eq!(
            binding_call(p, &src, path, &method, Some(&c), &[input])
                .await
                .unwrap(),
            [OUTPUT]
        );
        assert_wire(&seen, row);
        for (doc, input) in [
            (manual, input),
            (saved.as_str(), row["natural"].as_str().unwrap()),
        ] {
            let draft = conformant(doc);
            let binding = draft
                .bindings()
                .unwrap()
                .into_iter()
                .find(|b| b.data().unwrap().get("path").unwrap().as_str().as_deref() == Some(path))
                .unwrap();
            let key = &binding.operation_key();
            let seen = Rc::new(Seen::default());
            let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
            assert_eq!(
                operation_call(p, doc, key, &c, input).await.unwrap(),
                [OUTPUT]
            );
            assert_wire(&seen, row);
        }
    }
    let variants: Value = crate::wire_json::from_str(variants).unwrap();
    // Both kinds send bearer tokens with listed roles, cookie and query API keys,
    // and oauth2 and openIdConnect tokens. A query API key is a pair in the target.
    for (n, names, field, sent) in [
        (
            "roles",
            ["ServiceToken"],
            "authorization",
            "Bearer fixture-bearer-A",
        ),
        ("cookie", ["Other"], "cookie", "key=fixture-key-A"),
        ("oauth", ["Other"], "authorization", "Bearer fixture-key-A"),
        ("oidc", ["Other"], "authorization", "Bearer fixture-key-A"),
        (
            "query",
            ["Other"],
            "target",
            "https://api.example.test/items?key=fixture-key-A",
        ),
    ] {
        let s = source(kind, &variants[n].to_string());
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        let result = binding_call(
            p,
            &s,
            "/items",
            "get",
            Some(&value(context(&names))),
            &["{}"],
        )
        .await;
        assert_eq!(result.unwrap(), [OUTPUT], "{n}");
        let wire = seen.wires.borrow()[0].clone();
        if field == "target" {
            assert_eq!(wire["target"], sent, "{n}");
        } else {
            let headers = wire["headers"].as_array().unwrap();
            assert!(headers.iter().any(|h| h[0] == field && h[1] == sent), "{n}");
        }
        let (result, _) = pull(&OpenApi::default(), s.alone("api"), "api").await;
        assert!(
            !omitted(&result).contains(&(
                "/paths/~1items/get".to_owned(),
                "implementation-unsupported".to_owned()
            )),
            "{n}"
        );
    }
    // A scheme this implementation does not implement, or a sole mutualTLS alternative, for
    // which it holds no client certificate, is this implementation's limit; two credentials
    // in one header leave no alternative OA31-098 allows, so a kind rule excludes the target.
    // OpenAPI 3.0 defines no mutualTLS scheme, so there one is malformed and a kind rule
    // excludes the target its sole alternative names (OA30-024).
    let mtls = if v30 {
        "excluded"
    } else {
        "implementation-unsupported"
    };
    for (n, status) in [
        ("unknown", "implementation-unsupported"),
        ("mtls", mtls),
        ("collision", "excluded"),
    ] {
        let s = source(kind, &variants[n].to_string());
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        assert_eq!(
            binding_call(
                p,
                &s,
                "/items",
                "get",
                Some(&value(context(&["ServiceToken"]))),
                &["{}"]
            )
            .await
            .unwrap_err()
            .code(),
            "ERR_REFUSED",
            "{n}"
        );
        assert_eq!(seen.calls.get(), 0);
        let (result, pulled) = pull(&OpenApi::default(), s.alone("api"), "api").await;
        assert!(
            omitted(&result).contains(&("/paths/~1items/get".to_owned(), status.to_owned())),
            "{n}"
        );
        assert!(!pulled.operations().is_empty());
    }
    // An http scheme other than basic or bearer disables only its own alternative
    // (OA31-098), so `mixed-unsupported` is called under its bearer one.
    for (n, names) in [
        ("two-keys", vec!["PartnerKey", "SecondKey"]),
        ("duplicate-alternatives", vec!["ServiceToken"]),
        ("anonymous", vec![]),
        ("reordered", vec!["PartnerKey"]),
        ("mixed-unsupported", vec!["ServiceToken"]),
    ] {
        let s = source(kind, &variants[n].to_string());
        let mut c = context(&names);
        if n == "duplicate-alternatives" {
            c.as_object_mut().unwrap().remove("security");
        }
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        assert!(
            binding_call(p, &s, "/items", "get", Some(&value(c)), &["{}"])
                .await
                .is_ok(),
            "{n}"
        );
        assert_eq!(seen.calls.get(), 1);
    }
    for (n, names) in [("collision", vec!["ServiceToken", "Other"])] {
        let s = source(kind, &variants[n].to_string());
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        assert_eq!(
            binding_call(
                p,
                &s,
                "/items",
                "get",
                Some(&value(context(&names))),
                &["{}"]
            )
            .await
            .unwrap_err()
            .code(),
            "ERR_REFUSED"
        );
        assert_eq!(seen.calls.get(), 0);
    }
    let grouped = source(kind, &variants["key-collision"].to_string());
    for alias in ["PartnerKey", "Other"] {
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        let mut selected = context(&[alias]);
        selected["security"] = json!(["PartnerKey", "Other"]);
        assert_eq!(
            binding_call(
                p,
                &grouped,
                "/items",
                "get",
                Some(&value(selected)),
                &["{}"]
            )
            .await
            .unwrap(),
            [OUTPUT]
        );
        assert_eq!(seen.calls.get(), 1);
    }
    let good = context(&["ServiceToken"]);
    let mut contexts: Vec<(Value, &str)> = vec![(json!({}), "CONTEXT_REQUIRED")];
    // A credential not in its scheme's form, or one the bearer mechanism cannot carry,
    // refuses rather than counting as absent.
    for v in [
        Value::Null,
        json!(23),
        json!({}),
        json!("bad token"),
        json!("fixture-bearer-A\r\ninject: x"),
    ] {
        let mut c = good.clone();
        c["credentials"][ORIGIN]["ServiceToken"] = v;
        contexts.push((c, "ERR_REFUSED"));
    }
    // A key that is not a canonical origin refuses; a canonical origin of another
    // destination holds nothing for this one, so the chosen alternative's credential is
    // asked for.
    for (key, code) in [
        ("https://api.example.test/", "ERR_REFUSED"),
        ("https://api.example.test/tenant", "ERR_REFUSED"),
        ("https://api.example.test:443", "ERR_REFUSED"),
        ("HTTPS://API.EXAMPLE.TEST", "ERR_REFUSED"),
        ("not-a-url", "ERR_REFUSED"),
        ("ServiceToken", "ERR_REFUSED"),
        ("http://api.example.test", "CONTEXT_REQUIRED"),
        ("https://api.example.test:444", "CONTEXT_REQUIRED"),
        ("https://source.example.test", "CONTEXT_REQUIRED"),
    ] {
        let mut c = good.clone();
        c["credentials"] = json!({key: {"ServiceToken": "fixture-bearer-A"}});
        contexts.push((c, code));
    }
    // A set naming no alternative asks for `security` again; one the kinds cannot read
    // refuses.
    for (v, code) in [
        (json!(["Unknown"]), "CONTEXT_REQUIRED"),
        (json!([]), "CONTEXT_REQUIRED"),
        (json!(["ServiceToken", "ServiceToken"]), "ERR_REFUSED"),
        (json!(null), "ERR_REFUSED"),
        (json!("ServiceToken"), "ERR_REFUSED"),
    ] {
        let mut c = good.clone();
        c["security"] = v;
        contexts.push((c, code));
    }
    let mut missing = good.clone();
    missing["credentials"] = json!({});
    contexts.push((missing, "CONTEXT_REQUIRED"));
    let seen = Rc::new(Seen::default());
    let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
    // Same provider: A then B then absent. Context is never retained in its cache.
    for token in ["fixture-bearer-A", "fixture-bearer-B"] {
        let mut c = good.clone();
        c["credentials"][ORIGIN]["ServiceToken"] = json!(token);
        assert!(
            binding_call(&p, &src, "/items", "get", Some(&value(c)), &["{}"])
                .await
                .is_ok()
        );
    }
    let before = seen.calls.get();
    for (c, code) in contexts {
        let e = binding_call(&p, &src, "/items", "get", Some(&value(c)), &["{}"])
            .await
            .unwrap_err();
        assert_eq!(e.code(), code);
        let debug = format!("{e:?}");
        assert!(!debug.contains("fixture-"));
        assert!(!e.to_json().unwrap().text().contains("fixture-"));
        assert_eq!(seen.calls.get(), before);
    }
    // A context repeating a member name never becomes an attempt's context.
    for c in [
        format!(
            r#"{{"credentials":{{"{ORIGIN}":{{"ServiceToken":"fixture-bearer-A","ServiceToken":"fixture-bearer-B"}}}}}}"#
        ),
        r#"{"security":["ServiceToken"],"security":[]}"#.to_owned(),
    ] {
        unadmitted(&c);
        assert_eq!(seen.calls.get(), before);
    }
    // Members the kinds do not define change nothing: the earlier interface's flat
    // convenience supplies no credential, and beside the credential it is ignored.
    for alias in ["bearerToken", "equal"] {
        let mut c = good.clone();
        c["bearerToken"] = json!("fixture-CONFLICT");
        if alias != "equal" {
            c.as_object_mut().unwrap().remove("credentials");
        }
        let before = seen.calls.get();
        let result = binding_call(&p, &src, "/items", "get", Some(&value(c)), &["{}"]).await;
        if alias == "equal" {
            assert!(result.is_ok());
            let wires = seen.wires.borrow();
            let sent = wires.last().unwrap()["headers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h[0] == "authorization")
                .unwrap()[1]
                .clone();
            assert_eq!(sent, "Bearer fixture-bearer-A");
        } else {
            let e = result.unwrap_err();
            let offered = alternatives(&challenge(&e));
            assert_eq!(asked_credentials(&offered[0]), ["ServiceToken"]);
            assert_eq!(seen.calls.get(), before);
        }
    }
    for alias in ["apiKey", "apiKeys"] {
        let mut c = context(&["PartnerKey"]);
        c.as_object_mut().unwrap().remove("credentials");
        c[alias] = if alias == "apiKey" {
            json!("fixture-key-A")
        } else {
            json!({"PartnerKey":"fixture-key-A"})
        };
        let before = seen.calls.get();
        let e = binding_call(
            &p,
            &src,
            "/items/new",
            "post",
            Some(&value(c)),
            &["{\"body\":null}"],
        )
        .await
        .unwrap_err();
        let offered = alternatives(&challenge(&e));
        assert_eq!(asked_credentials(&offered[0]), ["PartnerKey"]);
        assert_eq!(seen.calls.get(), before);
    }
    for path in ["/choice", "/optional"] {
        // A credential for another origin satisfies nothing here, so the anonymous
        // alternative is used and no credential is sent.
        let before = seen.calls.get();
        binding_call(
            &p,
            &src,
            path,
            "get",
            Some(&value(
                json!({"credentials":{"https://elsewhere.example.test":{"ServiceToken":"fixture-bearer-A"}}}),
            )),
            &["{}"],
        )
        .await
        .unwrap();
        assert_eq!(seen.calls.get(), before + 1);
        assert!(
            seen.wires.borrow().last().unwrap()["headers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h[0] != "authorization")
        );
        assert!(
            binding_call(&p, &src, path, "get", Some(&value(context(&[]))), &["{}"])
                .await
                .is_ok()
        );
    }
    let two = source(kind, &variants["two-servers"].to_string());
    let e = binding_call(&p, &two, "/items", "get", None, &["{}"])
        .await
        .unwrap_err();
    let encoded = e.to_json().unwrap().text().into_owned();
    assert!(encoded.contains("\"server\""));
    assert!(!encoded.contains(kind));
    // The server is chosen first; no credential is asked for yet.
    assert!(!encoded.contains("\"credentials\""));
    let mut c = good.clone();
    c["server"] = json!({"url": "https://api.example.test"});
    assert!(
        binding_call(&p, &two, "/items", "get", Some(&value(c)), &["{}"])
            .await
            .is_ok()
    );
    // A final non-2xx completes unsuccessfully with no data, after its one request: a 401
    // to that first request asks for the destination's credentials again, and any other
    // status no `failure` maps completes with the kind's status code. The host's 302
    // carries no `Location`, so it is a final response, not a redirect to follow;
    // `crate::responses` follows redirects that carry one.
    for (status, code) in [
        (401, "CONTEXT_REQUIRED"),
        (403, CODE_STATUS),
        (302, CODE_STATUS),
    ] {
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), status, OUTPUT));
        assert_eq!(
            binding_call(
                p,
                &src,
                "/items",
                "get",
                Some(&value(good.clone())),
                &["{}"]
            )
            .await
            .unwrap_err()
            .code(),
            code
        );
        assert_eq!(seen.calls.get(), 1);
    }
    let seen = Rc::new(Seen::default());
    let p = OpenApi::default().with_transport(host(seen.clone(), 200, "{"));
    assert_eq!(
        binding_call(
            p,
            &src,
            "/items",
            "get",
            Some(&value(good.clone())),
            &["{}"]
        )
        .await
        .unwrap_err()
        .code(),
        CODE_RESPONSE
    );
    assert_eq!(seen.calls.get(), 1);
    // One request per invocation: from no value when input closes first, never from two.
    for (inputs, sent) in [(vec![], 1), (vec!["{}", "{}"], 0)] {
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        let result = binding_call(
            p,
            &src,
            "/items",
            "get",
            Some(&value(good.clone())),
            &inputs,
        )
        .await;
        if sent == 1 {
            assert_eq!(result.unwrap(), [OUTPUT]);
        } else {
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
        }
        assert_eq!(seen.calls.get(), sent);
    }
    let c = value(good.clone());
    for (limit, ok) in [(c.bytes().len(), true), (c.bytes().len() - 1, false)] {
        let mut o = Options::default();
        o.context_bytes = limit;
        let seen = Rc::new(Seen::default());
        let p = OpenApi::new(o)
            .unwrap()
            .with_transport(host(seen.clone(), 200, OUTPUT));
        assert_eq!(
            binding_call(p, &src, "/items", "get", Some(&c), &["{}"])
                .await
                .is_ok(),
            ok
        );
        assert_eq!(seen.calls.get(), usize::from(ok));
    }
    // The entry document's references resolve against its `location`; the application
    // supplies the referenced resource at that identity, and without it the call refuses.
    let mut o = Options::default();
    o.resources.push(
        openbindings_openapi::ResourceInput::at(
            "https://source.example.test/parts.json",
            if v30 {
                include_bytes!("auth-fixtures/parts-3.0.4.json").as_slice()
            } else {
                include_bytes!("auth-fixtures/parts-3.1.2.json").as_slice()
            },
        )
        .unwrap(),
    );
    let s = source(kind, &variants["references"].to_string());
    let reference_oracle = &oracle["requests"][0];
    let seen = Rc::new(Seen::default());
    let p = OpenApi::new(o.clone())
        .unwrap()
        .with_transport(host(seen.clone(), 200, OUTPUT));
    assert!(
        binding_call(p, &s, "/items", "get", Some(&c), &["{}"])
            .await
            .is_ok()
    );
    assert_wire(&seen, reference_oracle);
    assert!(
        !crate::wire_json::to_string(&*seen.wires.borrow())
            .unwrap()
            .contains("x-wrong-secondary")
    );
    let (_, pulled) = pull(&OpenApi::new(o.clone()).unwrap(), s.alone("api"), "api").await;
    let saved = pulled.value().text();
    let binding = pulled
        .bindings()
        .unwrap()
        .into_iter()
        .find(|b| b.data().unwrap().get("path").unwrap().as_str().as_deref() == Some("/items"))
        .unwrap();
    let name = &binding.operation_key();
    let seen = Rc::new(Seen::default());
    assert!(
        operation_call(
            OpenApi::new(o)
                .unwrap()
                .with_transport(host(seen.clone(), 200, OUTPUT)),
            &saved,
            name,
            &c,
            "{}"
        )
        .await
        .is_ok()
    );
    assert_wire(&seen, reference_oracle);
    assert!(
        !crate::wire_json::to_string(&*seen.wires.borrow())
            .unwrap()
            .contains("x-wrong-secondary")
    );
    let seen = Rc::new(Seen::default());
    assert_eq!(
        binding_call(
            OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT)),
            &s,
            "/items",
            "get",
            Some(&c),
            &["{}"]
        )
        .await
        .unwrap_err()
        .code(),
        "ERR_REFUSED"
    );
    assert_eq!(seen.calls.get(), 0);
}

/// Repeated resource/effect mix including a pending host and independent sibling.
pub async fn cycle(v30: bool) {
    use std::task::Poll;
    let (kind, text, _, _) = edition(v30);
    let src = source(kind, text);
    let good = value(context(&["ServiceToken"]));
    for (ctx, status, body, code, effects) in [
        (Some(&good), 200, OUTPUT, None, 1),
        (None, 200, OUTPUT, Some("CONTEXT_REQUIRED"), 0),
        (Some(&good), 401, OUTPUT, Some("CONTEXT_REQUIRED"), 1),
        (Some(&good), 403, OUTPUT, Some(CODE_STATUS), 1),
        (Some(&good), 200, "{", Some(CODE_RESPONSE), 1),
    ] {
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), status, body));
        let r = binding_call(p, &src, "/items", "get", ctx, &["{}"]).await;
        match code {
            None => assert_eq!(r.unwrap(), [OUTPUT]),
            Some(code) => assert_eq!(r.unwrap_err().code(), code),
        }
        assert_eq!(seen.calls.get(), effects);
    }
    let mut wrong = context(&["ServiceToken"]);
    wrong["credentials"] = json!({"https://wrong.test": {"ServiceToken": "fixture-bearer-A"}});
    let seen = Rc::new(Seen::default());
    assert_eq!(
        binding_call(
            OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT)),
            &src,
            "/items",
            "get",
            Some(&value(wrong)),
            &["{}"]
        )
        .await
        .unwrap_err()
        .code(),
        "CONTEXT_REQUIRED"
    );
    assert_eq!(seen.calls.get(), 0);
    struct Guard(Rc<Cell<usize>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }
    for abandon in [false, true] {
        let live = Rc::new(Cell::new(0));
        let effects = Rc::new(Cell::new(0));
        let count = effects.clone();
        let registered = live.clone();
        let p = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let registered = registered.clone();
                let count = count.clone();
                async move {
                    count.set(count.get() + 1);
                    let pending = request
                        .headers()
                        .iter()
                        .any(|h| h.value() == b"Bearer fixture-bearer-A");
                    if pending {
                        registered.set(registered.get() + 1);
                        let _guard = Guard(registered);
                        std::future::pending::<Outcome>().await
                    } else {
                        request
                            .invoke(cancel, &HostCapabilities::programmable(), |_, _| async {
                                let mut response = ResponseInput::new(
                                    200,
                                    vec![Header::new("content-type", "application/json")],
                                    Arc::from(OUTPUT.as_bytes()),
                                    BodyState::Complete,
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
                }
            },
        );
        let control = CancellationToken::new();
        let job = p
            .invoke(request(&src, "/items", "get", Some(&good)), control.clone())
            .unwrap();
        let (mut input, mut output) = job.split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        {
            let mut next = std::pin::pin!(event(&mut output));
            std::future::poll_fn(|cx| {
                assert!(next.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert_eq!(live.get(), 1);
        assert_eq!(effects.get(), 1);
        let mut sibling = context(&["ServiceToken"]);
        sibling["credentials"][ORIGIN]["ServiceToken"] = json!("fixture-bearer-B");
        assert!(
            binding_call(&p, &src, "/items", "get", Some(&value(sibling)), &["{}"])
                .await
                .is_ok()
        );
        assert_eq!(live.get(), 1);
        assert_eq!(effects.get(), 2);
        if !abandon {
            control.cancel();
            let Some(OutputEvent::Error(error)) = event(&mut output).await else {
                panic!("cancellation ends the attempt");
            };
            assert_eq!(error.code(), "ERR_CANCELLED");
        }
        drop(output);
        drop(input);
        assert_eq!(live.get(), 0);
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let before = p
            .invoke(request(&src, "/items", "get", Some(&good)), cancelled)
            .unwrap();
        let (mut input, mut output) = before.split();
        input.close();
        let Some(OutputEvent::Error(error)) = event(&mut output).await else {
            panic!("a cancelled attempt ends without effect");
        };
        assert_eq!(error.code(), "ERR_CANCELLED");
        assert_eq!(effects.get(), 2);
    }
}

pub async fn bounds(v30: bool) {
    let (kind, text, _, _) = edition(v30);
    let src = source(kind, text);
    let context = value(context(&["ServiceToken"]));
    // Exact retained metadata budget is measured from the observable acceptance edge.
    let mut lo = 0;
    let mut hi = 65536;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let mut o = Options::default();
        o.result_bytes = mid;
        let p = OpenApi::new(o).unwrap();
        if openbindings_source_pull::SourcePullerExt::pull_source(
            &p,
            openbindings_source_pull::PullRequest::new(src.alone("api"), "api"),
            CancellationToken::new(),
        )
        .await
        .is_ok()
        {
            hi = mid
        } else {
            lo = mid + 1
        }
    }
    assert!(lo > 0 && lo < 65536);
    for (n, ok) in [(lo, true), (lo - 1, false)] {
        let mut o = Options::default();
        o.result_bytes = n;
        let p = OpenApi::new(o).unwrap();
        assert_eq!(
            openbindings_source_pull::SourcePullerExt::pull_source(
                &p,
                openbindings_source_pull::PullRequest::new(src.alone("api"), "api"),
                CancellationToken::new(),
            )
            .await
            .is_ok(),
            ok
        );
    }
    // JSON response/input has no transport header relevance; count exactly the request headers.
    let seen = Rc::new(Seen::default());
    let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
    binding_call(p, &src, "/items", "get", Some(&context), &["{}"])
        .await
        .unwrap();
    let count = seen.wires.borrow()[0]["headers"].as_array().unwrap().len();
    for (n, ok) in [(count, true), (count - 1, false)] {
        let mut o = Options::default();
        o.limits.headers = n;
        let seen = Rc::new(Seen::default());
        let p = OpenApi::new(o)
            .unwrap()
            .with_transport(host(seen.clone(), 200, OUTPUT));
        let outcome = binding_call(p, &src, "/items", "get", Some(&context), &["{}"]).await;
        if ok {
            assert!(outcome.is_ok());
        } else {
            assert_eq!(outcome.unwrap_err().code(), "ERR_REFUSED");
        }
        assert_eq!(seen.calls.get(), usize::from(ok));
    }
    let e = binding_call(
        OpenApi::default().with_transport(host(Rc::new(Seen::default()), 200, OUTPUT)),
        &src,
        "/items",
        "get",
        None,
        &["{}"],
    )
    .await
    .unwrap_err();
    let n = e.to_json().unwrap().bytes().len();
    assert!(n >= 256);
    for (limit, code) in [(n, "CONTEXT_REQUIRED"), (n - 1, "ERR_EXECUTION_FAILED")] {
        let seen = Rc::new(Seen::default());
        let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
        let mut limits = openbindings_invocation::InvocationLimits::default();
        limits.max_error_bytes = limit;
        let call = p
            .invoke_with_limits(
                request(&src, "/items", "get", None),
                CancellationToken::new(),
                limits,
            )
            .unwrap();
        let (values, outcome) = drive(call, vec![JsonValue::parse("{}").unwrap()]).await;
        assert!(values.is_empty());
        assert_eq!(outcome.unwrap_err().code(), code);
        assert_eq!(seen.calls.get(), 0);
    }
}

pub async fn additional_admission(v30: bool) {
    let (kind, text, _, _) = edition(v30);
    let mut base: Value = crate::wire_json::from_str(text).unwrap();
    for header in ["X Partner Key", "", "content-TYPE"] {
        let mut doc = base.clone();
        doc["components"]["securitySchemes"]["PartnerKey"]["name"] = json!(header);
        let src = source(kind, &doc.to_string());
        let (result, _) = pull(&OpenApi::default(), src.alone("api"), "api").await;
        // OA31-098 leaves the target no usable alternative, so a kind rule excludes it.
        assert!(
            omitted(&result)
                .contains(&("/paths/~1items~1new/post".to_owned(), "excluded".to_owned()))
        );
    }
    base["components"]["securitySchemes"]["SecondToken"] = json!({"type":"http","scheme":"bearer"});
    base["paths"]["/items"]["get"]["security"] = json!([{"ServiceToken":[],"SecondToken":[]}]);
    let src = source(kind, &base.to_string());
    let (_, pulled) = pull(&OpenApi::default(), src.alone("api"), "api").await;
    // Both bearer names describe one Authorization field (OA31-098).
    assert!(offered(&pulled, "/items", "get").is_some());
    let src = source(kind, text);
    for token in ["", " ", "bad\r\nheader"] {
        let mut c = context(&["PartnerKey"]);
        c["credentials"][ORIGIN]["PartnerKey"] = json!(token);
        let seen = Rc::new(Seen::default());
        let result = binding_call(
            OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT)),
            &src,
            "/items/new",
            "post",
            Some(&value(c)),
            &["{\"body\":null}"],
        )
        .await;
        if token.is_empty() {
            assert!(result.is_ok());
            assert_eq!(seen.calls.get(), 1);
        } else {
            assert_eq!(result.unwrap_err().code(), "ERR_REFUSED");
            assert_eq!(seen.calls.get(), 0);
        }
    }
    // Credentials for two alternatives leave the choice to the caller.
    let mut both = context(&["ServiceToken", "PartnerKey"]);
    both.as_object_mut().unwrap().remove("security");
    let e = binding_call(
        OpenApi::default().with_transport(host(Rc::new(Seen::default()), 200, OUTPUT)),
        &src,
        "/choice",
        "get",
        Some(&value(both)),
        &["{}"],
    )
    .await
    .unwrap_err();
    let offered = alternatives(&challenge(&e));
    assert_eq!(offered.len(), 3);
    for alt in offered {
        // Each alternative is one exact scheme set at `security`.
        let schema = &alt["properties"]["security"];
        assert!(schema.is_object());
        if schema.get("const").is_none() {
            assert_eq!(schema["uniqueItems"], true);
            assert_eq!(schema["minItems"], schema["maxItems"]);
        }
    }
}
