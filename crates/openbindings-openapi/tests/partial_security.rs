//! OpenAPI 3.2 security with an unavailable scheme resource: only an explicit `security`
//! set naming a fully resolved alternative is used, and only for the call that names it.
//! No held credential, earlier call, cached reading or 401 elects or supplies another
//! alternative. Complete descriptions and the 3.0 and 3.1 kinds keep their own behavior.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use dynamic_openapi_client::{graph::ReferenceKind, inspect::Edition};
use openbindings_invocation::{BindingInvoker, CancellationToken};
use openbindings_openapi::{
    KIND_30, KIND_31, KIND_32, OpenApi, Options, Preflight, ResourceInput, ResourceLayout,
};
use sdk::{Call, TestCall, alternatives, challenge, selected};
use serde_json_compat::{Map, Value, json};
use wire::{Seen, Source, Wire, call, host, host_status, source};

const ORIGIN: &str = "https://api.example.test";
/// Never supplied, except to make the description complete.
const AUTH: &str = "https://docs.example.test/auth.json";
const SELECTION_REQUIRED: &str = "security-selection-required";

/// `Remote` resolves only through [`AUTH`]; the other alternatives are complete.
fn document(version: &str) -> Value {
    let get = json!({"get": {"responses": {"204": {"description": "empty"}}}});
    json!({
        "openapi": version,
        "info": {"title": "Partial security", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Remote": {"$ref": format!("{AUTH}#/Schemes/Remote")},
            "Key": {"type": "apiKey", "in": "header", "name": "X-Key"},
            "Token": {"type": "http", "scheme": "bearer"}
        }},
        "security": [{"Remote": []}, {"Key": []}, {"Token": []}, {}],
        "paths": {"/items": get, "/other": get}
    })
}

/// `a` and `b` are alternatives that both send the required query parameter `k`; `c`
/// sends a header of its own.
fn shared_parameter_document() -> Value {
    json!({
        "openapi": "3.2.0",
        "info": {"title": "Shared parameter", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "components": {"securitySchemes": {
            "Remote": {"$ref": format!("{AUTH}#/Schemes/Remote")},
            "a": {"type": "apiKey", "in": "query", "name": "k"},
            "b": {"type": "apiKey", "in": "query", "name": "k"},
            "c": {"type": "apiKey", "in": "header", "name": "X-C"}
        }},
        "paths": {"/items": {"get": {
            "security": [{"Remote": []}, {"a": []}, {"b": []}, {"c": []}],
            "parameters": [{"name": "k", "in": "query", "required": true, "schema": {"type": "string"}}],
            "responses": {"204": {"description": "empty"}}
        }}}
    })
}

/// Options that supply [`AUTH`], which makes either document complete.
fn complete() -> Options {
    let remote =
        json!({"Schemes": {"Remote": {"type": "apiKey", "in": "header", "name": "X-Remote"}}});
    let mut options = Options::default();
    options.resources = vec![
        ResourceInput::at(AUTH, remote.to_string().into_bytes())
            .unwrap()
            .layout(ResourceLayout::new().protocol(
                "/Schemes/Remote",
                ReferenceKind::SecurityScheme,
                Edition::OpenApi32,
            )),
    ];
    options
}

/// A credential `held-<name>` for each named scheme at the destination, and no choice.
fn held(names: &[&str]) -> Value {
    let entry: Map<String, Value> = names
        .iter()
        .map(|name| ((*name).to_owned(), json!(format!("held-{name}"))))
        .collect();
    json!({"credentials": {ORIGIN: entry}})
}

/// [`held`] with the explicit `security` set `choice`.
fn elected(choice: &[&str], names: &[&str]) -> Value {
    let mut context = held(names);
    context["security"] = json!(choice);
    context
}

/// The credential headers a request carried.
fn credentials(wire: &Wire) -> Vec<(&str, &str)> {
    ["authorization", "x-key", "x-c", "x-remote"]
        .into_iter()
        .filter_map(|name| wire.header(name).map(|value| (name, value)))
        .collect()
}

/// The reason code of a call refused before anything is sent.
async fn refusal<P: BindingInvoker>(
    provider: &P,
    src: &Source,
    path: &str,
    context: Option<&Value>,
) -> String {
    let binding = json!({"path": path, "method": "get"});
    let request = sdk::request(&src.kind, &src.data, &binding, context);
    let (result, why) = sdk::diagnosed(provider, request, &["{}"]).await;
    assert_eq!(
        result.unwrap_err().code(),
        "ERR_REFUSED",
        "{path} {context:?}"
    );
    let why = why.expect("a refusal reports its reason");
    sdk::openapi(&why).refusal().unwrap().code().to_owned()
}

#[tokio::test]
async fn one_cached_profile_never_carries_an_election_into_another_call() {
    let src = source(KIND_32, &document("3.2.0"), None);
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let both = ["Key", "Token"];
    let unchosen = || [None, Some(held(&both)), Some(held(&["Key"]))];
    for (choice, expected) in [
        (vec!["Key"], vec![("x-key", "held-Key")]),
        (vec!["Token"], vec![("authorization", "Bearer held-Token")]),
        (vec![], vec![]),
        (vec!["Key"], vec![("x-key", "held-Key")]),
    ] {
        call(
            &provider,
            &src,
            "/items",
            "get",
            &["{}"],
            Some(&elected(&choice, &both)),
        )
        .await
        .unwrap();
        let wire = seen.borrow_mut().pop().unwrap();
        assert_eq!(credentials(&wire), expected, "{choice:?}");
        // The next call through the same cached reading, of this target or another, makes
        // no choice: the last election, a held credential and the declared anonymous
        // alternative all stay unused.
        for path in ["/items", "/other"] {
            for context in unchosen() {
                assert_eq!(
                    refusal(&provider, &src, path, context.as_ref()).await,
                    SELECTION_REQUIRED,
                    "after {choice:?}: {path} {context:?}"
                );
            }
        }
        assert!(seen.borrow().is_empty(), "after {choice:?}");
    }
    // A set is the exact names of one resolved alternative: never a union, a case variant
    // or a set naming the unavailable scheme.
    for choice in [
        &["Key", "Token"][..],
        &["key"][..],
        &["Remote"][..],
        &["Key", "Remote"][..],
    ] {
        assert_eq!(
            refusal(&provider, &src, "/items", Some(&elected(choice, &both))).await,
            SELECTION_REQUIRED,
            "{choice:?}"
        );
    }

    // A preflight predicts the same, per context.
    let binding = json!({"path": "/items", "method": "get"});
    let preflight = |context: Option<&Value>| {
        sdk::checked_preflight(
            &provider,
            &sdk::request(KIND_32, &src.data, &binding, context),
        )
        .unwrap()
    };
    let required = |outcome: Preflight| matches!(outcome, Preflight::Refused(why) if why.code() == SELECTION_REQUIRED);
    assert!(matches!(
        preflight(Some(&elected(&["Key"], &["Key"]))),
        Preflight::Ready
    ));
    for context in unchosen() {
        assert!(required(preflight(context.as_ref())), "{context:?}");
    }
    let Preflight::Challenge(_) = preflight(Some(&json!({"security": ["Key"]}))) else {
        panic!("a chosen alternative without its credential asks for it")
    };

    // A source read in full, to judge its bindings without context, elects nothing either,
    // and calls through that full reading still decide per call.
    let control = CancellationToken::new();
    let obi = sdk::document(KIND_32, Some(&src.data), Some(&binding.to_string()));
    let whole = provider.prepare_source(obi.source(sdk::SOURCE).unwrap(), &control);
    assert!(whole.error().is_none());
    for _ in 0..2 {
        assert!(required(
            whole.preflight_details(sdk::BINDING, &control).unwrap()
        ));
    }
    call(
        &provider,
        &src,
        "/other",
        "get",
        &["{}"],
        Some(&elected(&["Token"], &both)),
    )
    .await
    .unwrap();
    let wire = seen.borrow_mut().pop().unwrap();
    assert_eq!(credentials(&wire), [("authorization", "Bearer held-Token")]);
    assert_eq!(
        refusal(&provider, &src, "/other", Some(&held(&both))).await,
        SELECTION_REQUIRED
    );

    // A provider sharing the cached reading inherits no choice from this one.
    let other = Seen::default();
    let shared = provider.share(host(other.clone()));
    assert_eq!(
        refusal(&shared, &src, "/items", Some(&held(&both))).await,
        SELECTION_REQUIRED
    );
    call(
        &shared,
        &src,
        "/items",
        "get",
        &["{}"],
        Some(&elected(&["Key"], &both)),
    )
    .await
    .unwrap();
    assert_eq!(credentials(&other.borrow()[0]), [("x-key", "held-Key")]);
    assert_eq!(
        refusal(&provider, &src, "/items", Some(&held(&both))).await,
        SELECTION_REQUIRED
    );
    assert!(seen.borrow().is_empty());
}

#[tokio::test]
async fn a_shared_parameter_takes_only_the_elected_alternatives_key() {
    let src = source(KIND_32, &shared_parameter_document(), None);
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(host(seen.clone()));
    let all = ["a", "b", "c"];

    // `b` would fill `k` for an elected `a` in a complete description. Here it is another
    // alternative's credential, so the chosen `a` is asked for, and nothing is sent.
    let error = call(
        &provider,
        &src,
        "/items",
        "get",
        &["{}"],
        Some(&elected(&["a"], &["b"])),
    )
    .await
    .unwrap_err();
    let offered = alternatives(&challenge(&error));
    assert_eq!(offered.len(), 1);
    assert_eq!(selected(&offered[0]), ["a"]);
    assert_eq!(sdk::credentials(&offered[0]), ["a"]);
    assert!(seen.borrow().is_empty());

    // With both held, the elected key alone fills `k`, once.
    for (choice, value) in [("a", "held-a"), ("b", "held-b")] {
        call(
            &provider,
            &src,
            "/items",
            "get",
            &["{}"],
            Some(&elected(&[choice], &all)),
        )
        .await
        .unwrap();
        let wire = seen.borrow_mut().pop().unwrap();
        assert_eq!(wire.target, format!("{ORIGIN}/items?k={value}"), "{choice}");
        assert_eq!(credentials(&wire), [], "{choice}");
    }

    // An elected alternative that does not send `k` cannot borrow it from `a` or `b`.
    let error = call(
        &provider,
        &src,
        "/items",
        "get",
        &["{}"],
        Some(&elected(&["c"], &all)),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "ERR_REFUSED");
    assert!(seen.borrow().is_empty());
    // The input may give `k` itself.
    let typed = r#"{"query":{"k":"typed"}}"#;
    call(
        &provider,
        &src,
        "/items",
        "get",
        &[typed],
        Some(&elected(&["c"], &all)),
    )
    .await
    .unwrap();
    let wire = seen.borrow_mut().pop().unwrap();
    assert_eq!(wire.target, format!("{ORIGIN}/items?k=typed"));
    assert_eq!(credentials(&wire), [("x-c", "held-c")]);

    // After a 401, no other alternative is offered in place of the elected one: not the
    // held keys whose parameter the input filled, nor the unavailable scheme.
    let rejected = Seen::default();
    let rejecting = provider.share(host_status(rejected.clone(), 401));
    let error = call(
        &rejecting,
        &src,
        "/items",
        "get",
        &[typed],
        Some(&elected(&["a"], &all)),
    )
    .await
    .unwrap_err();
    assert_ne!(error.code(), "CONTEXT_REQUIRED", "the input supplied `a`");
    let error = call(
        &rejecting,
        &src,
        "/items",
        "get",
        &[typed],
        Some(&elected(&["c"], &all)),
    )
    .await
    .unwrap_err();
    let offered: Vec<_> = alternatives(&challenge(&error))
        .iter()
        .map(selected)
        .collect();
    assert_eq!(offered, [vec!["c".to_owned()]]);
    {
        let rejected = rejected.borrow();
        assert_eq!(rejected.len(), 2, "one request per call");
        assert_eq!(credentials(&rejected[0]), []);
        assert_eq!(credentials(&rejected[1]), [("x-c", "held-c")]);
        assert!(
            rejected
                .iter()
                .all(|w| w.target == format!("{ORIGIN}/items?k=typed"))
        );
    }

    // A complete description keeps enlisting another alternative's key for the required
    // parameter, as it did before.
    let whole = Seen::default();
    let provider = OpenApi::new(complete())
        .unwrap()
        .with_transport(host(whole.clone()));
    call(
        &provider,
        &src,
        "/items",
        "get",
        &["{}"],
        Some(&elected(&["a"], &["b"])),
    )
    .await
    .unwrap();
    assert_eq!(whole.borrow()[0].target, format!("{ORIGIN}/items?k=held-b"));
}

#[tokio::test]
async fn downlevel_kinds_take_no_election_past_an_unavailable_scheme() {
    // Partial selection is the 3.2 kind's: under 3.0 and 3.1 a missing scheme resource
    // leaves the target unusable, whatever the context elects or holds.
    for (kind, version) in [(KIND_31, "3.1.2"), (KIND_30, "3.0.4")] {
        let src = source(kind, &document(version), None);
        let binding = json!({"path": "/items", "method": "get"});
        let mut codes = vec![];
        for context in [
            held(&["Key"]),
            elected(&["Key"], &["Key"]),
            elected(&[], &["Key"]),
        ] {
            let request = sdk::request(kind, &src.data, &binding, Some(&context));
            match OpenApi::default()
                .call_result(&request, Some(&sdk::value(&json!({}))))
                .await
            {
                Ok(Call::Refused(why)) => codes.push(why.code()),
                outcome => panic!("{version} {context}: {outcome:?}"),
            }
        }
        assert!(
            codes.iter().all(|code| *code == codes[0]),
            "{version} {codes:?}"
        );
        assert_ne!(codes[0], SELECTION_REQUIRED, "{version}");
    }
}
