//! Authenticated calls shared by native and local Wasm qualification: security
//! alternatives, credential origins, challenges, server choice and context bounds.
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
    BindingInvoker, BindingInvokerExt, CancellationToken, Context, ContextShapeError,
    InvocationError, InvocationSupport, OutputEvent,
};
use openbindings_openapi::{OpenApi, Options};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
pub const OUTPUT: &str = r#"{"ok":true,"n":9007199254740993,"label":"雪"}"#;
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
    crate::wire_json::from_str(error.data().unwrap().text()).unwrap()
}
/// Each alternative a challenge offers: its `oneOf` branches, or its one schema.
pub fn alternatives(challenge: &Value) -> Vec<Value> {
    let schema = &challenge["schema"];
    match schema.get("oneOf") {
        Some(branches) => branches.as_array().unwrap().clone(),
        None => vec![schema.clone()],
    }
}
/// What an alternative asks for at the configuration point `point`.
pub fn at_point<'a>(alternative: &'a Value, point: &str) -> &'a Value {
    &alternative["properties"]["configuration"]["properties"][point]
}
/// The credential names an alternative asks for.
pub fn asked_credentials(alternative: &Value) -> Vec<String> {
    names(&alternative["properties"]["credentials"]["required"])
}
/// The scheme names whose origin grants an alternative asks for at `point`.
pub fn asked_grants(alternative: &Value, point: &str) -> Vec<String> {
    names(&at_point(alternative, point)["properties"]["origins"]["required"])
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
        Err(ContextShapeError::DuplicateMember)
    ));
}
pub fn context(kind: &str, names: &[&str]) -> Value {
    let mut credentials = crate::wire_json::Map::new();
    let mut origins = crate::wire_json::Map::new();
    for n in names {
        credentials.insert(
            (*n).into(),
            json!(if *n == "ServiceToken" {
                "fixture-bearer-A"
            } else {
                "fixture-key-A"
            }),
        );
        origins.insert((*n).into(), json!(["https://api.example.test"]));
    }
    json!({"credentials":credentials,"configuration":{format!("{kind}.security"):{"schemes":names,"origins":origins}}})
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
    outcome.map(|()| values.iter().map(|v| v.text().to_owned()).collect())
}
pub async fn operation_call<P: BindingInvoker + InvocationSupport>(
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
        (data.get("path")?.as_str() == Some(path) && data.get("method")?.as_str() == Some(method))
            .then(|| b.key().to_owned())
    })
}
/// Each omitted target's pointer and status, from the pull report.
pub fn omitted(result: &openbindings_source_pull::PullResult) -> Vec<(String, String)> {
    let report: Value = crate::wire_json::from_str(result.value().value().text()).unwrap();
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
    let point = format!("{kind}.security");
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
            .get(binding.operation_key())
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
        .to_owned();
    for row in oracle["requests"].as_array().unwrap() {
        let names: Vec<_> = row["securitySchemes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        let mut c = context(kind, &names);
        c["credentials"] = row["credentials"].clone();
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
        for doc in [manual, &saved] {
            let draft = conformant(doc);
            let key = &draft
                .bindings()
                .unwrap()
                .into_iter()
                .find(|b| b.data().unwrap().get("path").unwrap().as_str() == Some(path))
                .unwrap()
                .operation_key()
                .to_owned();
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
    for n in [
        "mixed-unsupported",
        "roles",
        "query",
        "cookie",
        "oauth",
        "oidc",
        "unknown",
        "mtls",
        "collision",
        "key-collision",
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
                Some(&value(context(kind, &["ServiceToken"]))),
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
        assert!(omitted(&result).contains(&(
            "/paths/~1items/get".to_owned(),
            "implementation-unsupported".to_owned()
        )));
        assert!(!pulled.operations().is_empty());
    }
    for (n, names) in [
        ("two-keys", vec!["PartnerKey", "SecondKey"]),
        ("duplicate-alternatives", vec!["ServiceToken"]),
        ("anonymous", vec![]),
        ("reordered", vec!["PartnerKey"]),
    ] {
        let s = source(kind, &variants[n].to_string());
        let mut c = context(kind, &names);
        if n == "duplicate-alternatives" {
            c["configuration"][&point]
                .as_object_mut()
                .unwrap()
                .remove("schemes");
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
    for (n, names) in [
        ("collision", vec!["ServiceToken", "Other"]),
        ("key-collision", vec!["PartnerKey", "Other"]),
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
                Some(&value(context(kind, &names))),
                &["{}"]
            )
            .await
            .unwrap_err()
            .code(),
            "ERR_REFUSED"
        );
        assert_eq!(seen.calls.get(), 0);
    }
    let good = context(kind, &["ServiceToken"]);
    let mut contexts: Vec<(Value, &str)> = vec![(json!({}), "CONTEXT_REQUIRED")];
    for v in [
        Value::Null,
        json!(23),
        json!({}),
        json!("bad token"),
        json!("fixture-bearer-A\r\ninject: x"),
    ] {
        let mut c = good.clone();
        c["credentials"]["ServiceToken"] = v;
        contexts.push((c, "ERR_REFUSED"));
    }
    for v in [
        json!(null),
        json!([]),
        json!([23]),
        json!(["not-a-url"]),
        json!(["https://api.example.test", "not-a-url"]),
        json!(["http://api.example.test"]),
        json!(["https://api.example.test:444"]),
        json!(["https://source.example.test"]),
    ] {
        let mut c = good.clone();
        c["configuration"][&point]["origins"]["ServiceToken"] = v;
        contexts.push((c, "ERR_REFUSED"));
    }
    for v in [
        json!(["Unknown"]),
        json!(["ServiceToken", "ServiceToken"]),
        json!(null),
        json!([]),
    ] {
        let mut c = good.clone();
        c["configuration"][&point]["schemes"] = v;
        contexts.push((c, "ERR_REFUSED"));
    }
    let mut missing = good.clone();
    missing["credentials"] = json!({});
    contexts.push((missing, "CONTEXT_REQUIRED"));
    let mut missing = good.clone();
    missing["configuration"][&point]
        .as_object_mut()
        .unwrap()
        .remove("origins");
    contexts.push((missing, "CONTEXT_REQUIRED"));
    let wrong_kind = if v30 {
        openbindings_openapi::KIND_31
    } else {
        openbindings_openapi::KIND_30
    };
    contexts.push((context(wrong_kind, &["ServiceToken"]), "CONTEXT_REQUIRED"));
    let seen = Rc::new(Seen::default());
    let p = OpenApi::default().with_transport(host(seen.clone(), 200, OUTPUT));
    // Same provider: A then B then absent. Context is never retained in its cache.
    for token in ["fixture-bearer-A", "fixture-bearer-B"] {
        let mut c = good.clone();
        c["credentials"]["ServiceToken"] = json!(token);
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
        r#"{"credentials":{"ServiceToken":"fixture-bearer-A","ServiceToken":"fixture-bearer-B"}}"#
            .to_owned(),
        format!(r#"{{"configuration":{{"{point}":{{"schemes":["ServiceToken"],"schemes":[]}}}}}}"#),
    ] {
        unadmitted(&c);
        assert_eq!(seen.calls.get(), before);
    }
    // Canonical origins; members the kinds do not define change nothing.
    for alias in ["bearerToken", "equal"] {
        let mut c = good.clone();
        c["bearerToken"] = json!("fixture-CONFLICT");
        if alias != "equal" {
            c.as_object_mut().unwrap().remove("credentials");
        }
        c["configuration"][&point]["origins"]["ServiceToken"] =
            json!(["HTTPS://API.EXAMPLE.TEST:443"]);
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
            // The earlier interface's flat convenience supplies no credential.
            let e = result.unwrap_err();
            let offered = alternatives(&challenge(&e));
            assert_eq!(asked_credentials(&offered[0]), ["ServiceToken"]);
            assert_eq!(seen.calls.get(), before);
        }
    }
    for alias in ["apiKey", "apiKeys"] {
        let mut c = context(kind, &["PartnerKey"]);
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
        let before = seen.calls.get();
        let e = binding_call(
            &p,
            &src,
            path,
            "get",
            Some(&value(
                json!({"credentials":{"ServiceToken":"fixture-bearer-A"}}),
            )),
            &["{}"],
        )
        .await
        .unwrap_err();
        assert_eq!(e.code(), "CONTEXT_REQUIRED");
        assert_eq!(seen.calls.get(), before);
        assert!(
            binding_call(
                &p,
                &src,
                path,
                "get",
                Some(&value(context(kind, &[]))),
                &["{}"]
            )
            .await
            .is_ok()
        );
    }
    let two = source(kind, &variants["two-servers"].to_string());
    let e = binding_call(&p, &two, "/items", "get", None, &["{}"])
        .await
        .unwrap_err();
    let encoded = e.to_json().unwrap().text().to_owned();
    assert!(encoded.contains(&format!("{kind}.server")));
    // The server is chosen first; no credential is asked for yet.
    assert!(!encoded.contains("\"credentials\""));
    let mut c = good.clone();
    c["configuration"][format!("{kind}.server")] = json!({"url": "https://api.example.test"});
    assert!(
        binding_call(&p, &two, "/items", "get", Some(&value(c)), &["{}"])
            .await
            .is_ok()
    );
    // A final non-2xx completes unsuccessfully with no data, after its one request. The
    // host's 302 carries no `Location`, so it is a final response, not a redirect to
    // follow; `crate::responses` follows redirects that carry one.
    for status in [401, 403, 302] {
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
            "ERR_EXECUTION_FAILED"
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
        "ERR_EXECUTION_FAILED"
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
    let name = &pulled
        .bindings()
        .unwrap()
        .into_iter()
        .find(|b| b.data().unwrap().get("path").unwrap().as_str() == Some("/items"))
        .unwrap()
        .operation_key()
        .to_owned();
    let seen = Rc::new(Seen::default());
    assert!(
        operation_call(
            OpenApi::new(o)
                .unwrap()
                .with_transport(host(seen.clone(), 200, OUTPUT)),
            saved,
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
    let good = value(context(kind, &["ServiceToken"]));
    for (ctx, status, body, code, effects) in [
        (Some(&good), 200, OUTPUT, None, 1),
        (None, 200, OUTPUT, Some("CONTEXT_REQUIRED"), 0),
        (Some(&good), 401, OUTPUT, Some("ERR_EXECUTION_FAILED"), 1),
        (Some(&good), 200, "{", Some("ERR_EXECUTION_FAILED"), 1),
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
    let mut wrong = context(kind, &["ServiceToken"]);
    wrong["configuration"][format!("{kind}.security")]["origins"]["ServiceToken"] =
        json!(["https://wrong.test"]);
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
        "ERR_REFUSED"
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
        let mut sibling = context(kind, &["ServiceToken"]);
        sibling["credentials"]["ServiceToken"] = json!("fixture-bearer-B");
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
    let context = value(context(kind, &["ServiceToken"]));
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
        let call = p
            .invoke_with_limits(
                request(&src, "/items", "get", None),
                CancellationToken::new(),
                openbindings_invocation::InvocationLimits {
                    max_error_bytes: limit,
                    ..Default::default()
                },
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
        assert!(omitted(&result).contains(&(
            "/paths/~1items~1new/post".to_owned(),
            "implementation-unsupported".to_owned()
        )));
    }
    base["components"]["securitySchemes"]["SecondToken"] = json!({"type":"http","scheme":"bearer"});
    base["paths"]["/items"]["get"]["security"] = json!([{"ServiceToken":[],"SecondToken":[]}]);
    let src = source(kind, &base.to_string());
    let (result, pulled) = pull(&OpenApi::default(), src.alone("api"), "api").await;
    assert!(offered(&pulled, "/items", "get").is_none());
    assert!(omitted(&result).contains(&(
        "/paths/~1items/get".to_owned(),
        "implementation-unsupported".to_owned()
    )));
    let src = source(kind, text);
    let point = format!("{kind}.security");
    for token in ["", " ", "bad\r\nheader"] {
        let mut c = context(kind, &["PartnerKey"]);
        c["credentials"]["PartnerKey"] = json!(token);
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
    let mut both = context(kind, &["ServiceToken", "PartnerKey"]);
    both["configuration"][&point]
        .as_object_mut()
        .unwrap()
        .remove("schemes");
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
        // Each alternative is one exact scheme set at the security point.
        let schema = &at_point(&alt, &point)["properties"]["schemes"];
        assert!(schema.is_object());
        if schema.get("const").is_none() {
            assert_eq!(schema["uniqueItems"], true);
            assert_eq!(schema["minItems"], schema["maxItems"]);
        }
    }
}
