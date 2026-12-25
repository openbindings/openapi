//! Swagger 2.0 `allowEmptyValue` (§6.4.9) on query parameters, scalar and under
//! `collectionFormat: multi`. A call sends an empty value only for a parameter whose
//! effective declaration sets `allowEmptyValue: true`, and refuses one otherwise before any
//! request. A recording host counts what reaches the wire, so each refusal is shown to send
//! nothing. A pull writes the rule into the operation's input, and a later pull reports a
//! changed declaration, or an input pulled before the rule, without replacing an author's
//! binding data.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;
use openbindings::{ConformantDocument, Document, Edit};
use openbindings_invocation::BindingRequest;
use openbindings_openapi::{KIND_20, OpenApi, Preflight, Refusal, RefusalClass};
use serde_json_compat::{Value, json};
use wire::{Seen, Wire};

const PATH: &str = "/search";
const TARGET: &str = "https://api.example.test/v1/search";
const BINDING: &str = "search.api";

/// One GET whose query parameters cover an absent, `false` and `true` permission on a
/// scalar and a `multi` array, a required parameter, and Path Item parameters the operation
/// overrides in both directions. The rest show how the projection treats other constraints.
fn description() -> Value {
    json!({
        "swagger": "2.0",
        "info": {"title": "Search", "version": "1"},
        "host": "api.example.test",
        "basePath": "/v1",
        "schemes": ["https"],
        "paths": {PATH: {
            "parameters": [
                {"name": "scope", "in": "query", "type": "string", "allowEmptyValue": true},
                {"name": "via", "in": "query", "type": "string"}
            ],
            "get": {
                "operationId": "search",
                "parameters": [
                    {"name": "need", "in": "query", "required": true, "type": "string"},
                    {"name": "q", "in": "query", "type": "string"},
                    {"name": "strict", "in": "query", "type": "string", "allowEmptyValue": false},
                    {"name": "open", "in": "query", "type": "string", "allowEmptyValue": true},
                    {"name": "tags", "in": "query", "type": "array", "items": {"type": "string"},
                     "collectionFormat": "multi"},
                    {"name": "marks", "in": "query", "type": "array", "items": {"type": "string"},
                     "collectionFormat": "multi", "allowEmptyValue": true},
                    {"name": "scope", "in": "query", "type": "string"},
                    {"name": "via", "in": "query", "type": "string", "allowEmptyValue": true},
                    {"name": "code", "in": "query", "type": "string", "minLength": 3},
                    {"name": "blank", "in": "query", "type": "string", "minLength": 0},
                    {"name": "sort", "in": "query", "type": "string", "enum": ["", "asc"]},
                    {"name": "page", "in": "query", "type": "integer"}
                ],
                "responses": {"204": {"description": "empty"}}
            }
        }}
    })
}

fn data(description: &Value) -> String {
    sdk::source_data(description, None)
}

/// A native request holding `need: "x"` and the members of `query`, which may replace it.
fn native(query: Value) -> Value {
    let mut members = json!({"need": "x"});
    for (name, value) in query.as_object().unwrap() {
        members[name.as_str()] = value.clone();
    }
    json!({"query": members})
}

/// What one call did: the refusal it ended with, its terminal code, and every request
/// that reached the host.
struct Call {
    refusal: Option<Refusal>,
    error: Option<String>,
    sent: Vec<Wire>,
}
impl Call {
    fn explain(&self) -> String {
        let reason = self.refusal.as_ref().map(ToString::to_string);
        let targets: Vec<&str> = self.sent.iter().map(|w| w.target.as_str()).collect();
        format!("{:?}; {reason:?}; sent {targets:?}", self.error)
    }
    /// The query pairs of the one request sent, in ascending order, joined by `&`.
    fn pairs(&self) -> String {
        let explain = self.explain();
        assert_eq!(self.error, None, "{explain}");
        let [wire] = self.sent.as_slice() else {
            panic!("expected one request; {explain}");
        };
        let target = wire.target.as_str();
        let (target, query) = target.split_once('?').unwrap_or((target, ""));
        assert_eq!(target, TARGET, "{explain}");
        let mut pairs: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
        pairs.sort();
        pairs.join("&")
    }
    /// The refusal of a call that sent nothing.
    fn refusal(&self) -> &Refusal {
        let explain = self.explain();
        assert!(self.sent.is_empty(), "{explain}");
        assert_eq!(self.error.as_deref(), Some("ERR_REFUSED"), "{explain}");
        self.refusal.as_ref().expect("a refusal")
    }
    /// The refusal of a call that sent nothing, with `code`.
    fn refused(&self, code: &str) -> &Refusal {
        let refusal = self.refusal();
        assert_eq!(refusal.code(), code, "{}", self.explain());
        refusal
    }
    /// A refusal of the empty string at `at` in the input, with `remedy`.
    fn empty(&self, at: &str, remedy: (&str, &str)) {
        let why = self.refused("parameter-value-unsendable");
        let message = why.message().unwrap_or_default();
        assert!(
            message.contains("allowEmptyValue: true") && message.contains(at),
            "{message}"
        );
        let found = (why.remedy().kind(), why.remedy().target());
        assert_eq!(found, remedy, "{why}");
    }
}

async fn invoke(request: BindingRequest, input: &Value) -> Call {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let text = input.to_string();
    let (result, why) = sdk::diagnosed(&provider, request, &[text.as_str()]).await;
    let refusal = why
        .as_ref()
        .and_then(|why| sdk::openapi(why).refusal())
        .cloned();
    let sent = seen.borrow().clone();
    Call {
        refusal,
        error: result.err().map(|e| e.code().to_owned()),
        sent,
    }
}

/// A call of an authored binding with `map` as its data's member map, or none.
async fn call(map: Option<Value>, input: &Value) -> Call {
    let mut binding = json!({"path": PATH, "method": "get"});
    if let Some(map) = map {
        binding["input"] = map;
    }
    invoke(
        sdk::request(KIND_20, &data(&description()), &binding, None),
        input,
    )
    .await
}

#[tokio::test]
async fn a_native_request_sends_an_empty_query_value_only_where_its_declaration_permits() {
    for (query, expected) in [
        // An omitted optional parameter stays omitted, permitted or not.
        (json!({}), "need=x"),
        // A space, false and 0 are values, never empty ones.
        (json!({"q": " "}), "need=x&q=%20"),
        (json!({"q": false}), "need=x&q=false"),
        (json!({"q": 0}), "need=x&q=0"),
        // allowEmptyValue: true sends name=, once per empty multi item.
        (json!({"open": ""}), "need=x&open="),
        (json!({"marks": [""]}), "marks=&need=x"),
        (json!({"marks": ["", "y"]}), "marks=&marks=y&need=x"),
        (json!({"tags": ["y", "z"]}), "need=x&tags=y&tags=z"),
        // The operation's declaration grants what the Path Item's did not.
        (json!({"via": ""}), "need=x&via="),
    ] {
        let done = call(None, &native(query.clone())).await;
        assert_eq!(done.pairs(), expected, "{query}");
    }
    // The message names where the empty string is, and the remedy the parameter holding it.
    for (query, at) in [
        // A required parameter supplied empty is refused, as an optional one is.
        (json!({"need": ""}), "/query/need"),
        (json!({"q": ""}), "/query/q"),
        (json!({"strict": ""}), "/query/strict"),
        // The operation's declaration withdraws what the Path Item's granted.
        (json!({"scope": ""}), "/query/scope"),
        // Each multi item is its own pair.
        (json!({"tags": [""]}), "/query/tags/0"),
        (json!({"tags": ["y", ""]}), "/query/tags/1"),
        // Neither a minLength of 0 nor an enum holding "" permits an empty value.
        (json!({"blank": ""}), "/query/blank"),
        (json!({"sort": ""}), "/query/sort"),
    ] {
        let parameter: Vec<&str> = at.splitn(4, '/').take(3).collect();
        let parameter = parameter.join("/");
        let refused = call(None, &native(query)).await;
        refused.empty(at, ("input", parameter.as_str()));
    }
    // A required parameter left out is still absent. Under multi an empty array could not be
    // told from absence, permitted or not (OA20-024), and a null is no array.
    let absent = call(None, &json!({"query": {}})).await;
    absent.refused("parameter-required-absent");
    for name in ["tags", "marks"] {
        let refused = call(None, &native(json!({name: []}))).await;
        let why = refused.refused("parameter-value-unsendable");
        let message = why.message().unwrap_or_default();
        let at = format!("/query/{name}");
        assert!(
            message.contains(&format!("{at:?} is an empty array")),
            "{message}"
        );
        assert!(!message.contains("allowEmptyValue"), "{message}");
        assert_eq!(
            (why.remedy().kind(), why.remedy().target()),
            ("input", at.as_str())
        );
        let refused = call(None, &native(json!({name: null}))).await;
        let why = refused.refused("parameter-value-unsendable");
        let message = why.message().unwrap_or_default();
        assert!(!message.contains("allowEmptyValue"), "{message}");
        assert!(message.contains("needs an array of string"), "{message}");
    }
    // A scalar declaration takes one scalar. A null, array or object given to one meets the
    // refusal an array with no empty string meets, and the permission changes nothing.
    let control = call(None, &native(json!({"q": ["y", "z"]}))).await;
    let code = control.refusal().code().to_owned();
    for name in ["q", "open"] {
        for value in [
            json!(null),
            json!([]),
            json!([""]),
            json!(["y", ""]),
            json!({}),
            json!({"a": ""}),
            json!({"a": "y"}),
        ] {
            let refused = call(None, &native(json!({name: value.clone()}))).await;
            let why = refused.refused(&code);
            let message = why.message().unwrap_or_default();
            assert!(
                !message.contains("allowEmptyValue"),
                "{name}: {value}: {message}"
            );
        }
    }
}

#[tokio::test]
async fn a_referenced_or_malformed_permission_is_read_from_the_effective_declaration() {
    let mut api = description();
    api["parameters"] = json!({
        "linked": {"name": "linked", "in": "query", "type": "string", "allowEmptyValue": true},
        "closed": {"name": "closed", "in": "query", "type": "string"}
    });
    let parameters = api["paths"][PATH]["get"]["parameters"]
        .as_array_mut()
        .unwrap();
    parameters.extend([
        json!({"name": "odd", "in": "query", "type": "string", "allowEmptyValue": "true"}),
        json!({"$ref": "#/parameters/linked"}),
        json!({"$ref": "#/parameters/closed"}),
    ]);
    let binding = json!({"path": PATH, "method": "get"});
    let request = || sdk::request(KIND_20, &data(&api), &binding, None);
    // A reference stands for its target, whose permission counts.
    let done = invoke(request(), &native(json!({"linked": ""}))).await;
    assert_eq!(done.pairs(), "linked=&need=x");
    invoke(request(), &native(json!({"closed": ""})))
        .await
        .empty("/query/closed", ("input", "/query/closed"));
    // A string "true" permits nothing, and the target stays usable.
    invoke(request(), &native(json!({"odd": ""})))
        .await
        .empty("/query/odd", ("input", "/query/odd"));
    let done = invoke(request(), &native(json!({"odd": "y"}))).await;
    assert_eq!(done.pairs(), "need=x&odd=y");
}

#[tokio::test]
async fn a_member_map_and_its_constants_meet_the_same_rule() {
    let map = || Some(json!({"query": {"need": "need", "q": "text", "tags": "labels"}}));
    let done = call(map(), &json!({"need": "x"})).await;
    assert_eq!(done.pairs(), "need=x");
    let done = call(map(), &json!({"need": "x", "text": "y"})).await;
    assert_eq!(done.pairs(), "need=x&q=y");
    call(map(), &json!({"need": "x", "text": ""}))
        .await
        .empty("/text", ("input", "/text"));
    call(map(), &json!({"need": "x", "labels": ["y", ""]}))
        .await
        .empty("/labels/1", ("input", "/labels"));

    // A constant is in every call, so a preflight refuses an empty one without permission
    // and admits one with it.
    let request = |slots: Value| {
        let binding = json!({"path": PATH, "method": "get", "input": {"query": slots}});
        sdk::request(KIND_20, &data(&description()), &binding, None)
    };
    for (slots, at) in [
        (
            json!({"need": "need", "q": {"const": ""}}),
            "/input/query/q/const",
        ),
        (
            json!({"need": "need", "tags": {"const": ["y", ""]}}),
            "/input/query/tags/const/1",
        ),
    ] {
        let preflight = sdk::checked_preflight(&OpenApi::default(), &request(slots.clone()));
        let Ok(Preflight::Refused(why)) = preflight else {
            panic!("an empty constant must be refused before input: {slots}");
        };
        assert_eq!(why.code(), "parameter-value-unsendable", "{why}");
        assert!(why.message().unwrap_or_default().contains(at), "{why}");
        let found = (why.remedy().kind(), why.remedy().target());
        assert_eq!(found, ("bindingData", at.trim_end_matches("/1")), "{why}");
        invoke(request(slots), &json!({"need": "x"}))
            .await
            .refused("parameter-value-unsendable");
    }
    let slots = json!({"need": "need", "open": {"const": ""}, "marks": {"const": [""]}});
    let preflight = sdk::checked_preflight(&OpenApi::default(), &request(slots.clone()));
    assert!(matches!(preflight, Ok(Preflight::Ready)), "{slots}");
    let done = invoke(request(slots), &json!({"need": "x"})).await;
    assert_eq!(done.pairs(), "marks=&need=x&open=");
}

/// The document with the source's description replaced.
fn described(document: &ConformantDocument, description: &Value) -> ConformantDocument {
    edit(
        document,
        &[Edit::set(
            &["sources", sdk::SOURCE, "data"],
            sdk::value(&json!({"document": description.to_string()})),
        )],
    )
}
fn edit(document: &ConformantDocument, edits: &[Edit]) -> ConformantDocument {
    Document::parse(&*document.value().text())
        .unwrap()
        .edit(edits)
        .unwrap()
        .validate()
        .unwrap()
        .conformant()
        .expect("conformant edited document")
}
/// The report of a pull of `document`, and the pull.
async fn report(document: ConformantDocument) -> (Value, sdk::Pulled) {
    let pulled = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE)
        .await
        .ok()
        .unwrap();
    (sdk::result_json(&pulled.result), pulled)
}
/// The `existing` entry for the binding.
fn entry(result: &Value) -> &Value {
    result["report"]["existing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["binding"] == BINDING)
        .unwrap_or_else(|| panic!("no entry for {BINDING}: {result}"))
}

#[tokio::test]
async fn a_pull_projects_the_rule_and_a_refresh_reports_a_changed_declaration() {
    let fresh = sdk::pull_new(&OpenApi::default(), KIND_20, &data(&description()))
        .await
        .ok()
        .unwrap();
    let result = sdk::result_json(&fresh.result);
    let input = &result["additions"]["operations"]["search"]["input"];
    let nonempty = json!({"type": "string", "minLength": 1});
    let string = json!({"type": "string"});
    assert_eq!(
        input["properties"],
        json!({
            "need": nonempty, "q": nonempty, "strict": nonempty, "open": string,
            "tags": {"type": "array", "items": nonempty, "minItems": 1},
            "marks": {"type": "array", "items": string, "minItems": 1},
            "scope": nonempty, "via": string,
            // A larger bound stays, a smaller one is raised, and enum and type stay as
            // declared.
            "code": {"type": "string", "minLength": 3},
            "blank": nonempty,
            "sort": {"type": "string", "enum": ["", "asc"], "minLength": 1},
            "page": {"type": "integer"}
        }),
        "{input}"
    );
    assert_eq!(input["required"], json!(["need"]));
    // A caller who checks input against the schema finds what a call refuses. The call
    // itself evaluates no schema.
    let schema = sdk::value(input);
    let empty = r#"{"need":"x","q":""}"#;
    let item = r#"{"need":"x","tags":["y",""]}"#;
    let none = r#"{"need":"x","tags":[]}"#;
    let permitted = r#"{"need":"x","open":"","marks":[""]}"#;
    assert!(!sdk::satisfies(&schema, empty));
    assert!(!sdk::satisfies(&schema, item));
    assert!(!sdk::satisfies(&schema, none));
    assert!(!sdk::satisfies(&schema, r#"{"need":"x","marks":[]}"#));
    assert!(sdk::satisfies(&schema, permitted));

    // The pulled binding sends and refuses as an authored one does.
    let pulled = || BindingRequest::new(fresh.document.clone(), BINDING);
    invoke(pulled(), &json!({"need": "x", "q": ""}))
        .await
        .empty("/q", ("input", "/q"));
    let sent = json!({"need": "x", "open": "", "marks": ["", "y"]});
    let done = invoke(pulled(), &sent).await;
    assert_eq!(done.pairs(), "marks=&marks=y&need=x&open=");

    // A repeated pull finds the binding current.
    let (again, _) = report(fresh.document.clone()).await;
    assert_eq!(entry(&again)["status"], "current", "{again}");

    // The declaration changes. q gains the permission and open loses it.
    let mut changed = description();
    let parameters = changed["paths"][PATH]["get"]["parameters"]
        .as_array_mut()
        .unwrap();
    parameters[1]["allowEmptyValue"] = json!(true);
    parameters[3]
        .as_object_mut()
        .unwrap()
        .remove("allowEmptyValue");
    let (stale, _) = report(described(&fresh.document, &changed)).await;
    let found = entry(&stale);
    assert_eq!(found["status"], "stale", "{stale}");
    assert_eq!(found["change"], "breaking", "{found}");
    let proposed = &found["proposal"]["input"]["properties"];
    assert_eq!(proposed["q"], string, "{found}");
    assert_eq!(proposed["open"], nonempty, "{found}");

    // An author's member map renames q and carries a note. Once the author takes the
    // input that map gives, the binding is current.
    let map = json!({"query": {"need": "need", "q": "text"}});
    let authored = edit(
        &fresh.document,
        &[
            Edit::set(&["bindings", BINDING, "data", "input"], sdk::value(&map)),
            Edit::set(
                &["bindings", BINDING, "data", "x-note"],
                sdk::value(&json!("authored")),
            ),
        ],
    );
    let (result, _) = report(authored.clone()).await;
    let found = entry(&result);
    assert_eq!(found["status"], "stale", "{result}");
    assert_eq!(found["proposal"]["input"]["properties"]["text"], nonempty);
    let taken = edit(
        &authored,
        &[Edit::set(
            &["operations", "search", "input"],
            sdk::value(&found["proposal"]["input"]),
        )],
    );
    let (result, _) = report(taken.clone()).await;
    assert_eq!(entry(&result)["status"], "current", "{result}");

    // The changed declaration then proposes only the input the authored map gives, and the
    // map and note stay the author's.
    let (result, pulled) = report(described(&taken, &changed)).await;
    let found = entry(&result);
    assert_eq!(found["status"], "stale", "{result}");
    assert!(found["proposal"].get("data").is_none(), "{found}");
    assert_eq!(found["proposal"]["input"]["properties"]["text"], string);
    let held: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    let data = &held["bindings"][BINDING]["data"];
    assert_eq!(data["input"], map);
    assert_eq!(data["x-note"], "authored");
}

#[tokio::test]
async fn a_binding_pulled_before_the_rule_is_stale_and_keeps_its_data() {
    let fresh = sdk::pull_new(&OpenApi::default(), KIND_20, &data(&description()))
        .await
        .ok()
        .unwrap();
    let result = sdk::result_json(&fresh.result);
    let input = &result["additions"]["operations"]["search"]["input"];
    // The input an earlier pull wrote, with the declared constraints and no minLength added.
    let string = json!({"type": "string"});
    let mut old = input.clone();
    for name in ["need", "q", "strict", "scope"] {
        old["properties"][name] = string.clone();
    }
    old["properties"]["tags"]["items"] = string.clone();
    old["properties"]["blank"] = json!({"type": "string", "minLength": 0});
    old["properties"]["sort"] = json!({"type": "string", "enum": ["", "asc"]});
    let earlier = edit(
        &fresh.document,
        &[
            Edit::set(&["operations", "search", "input"], sdk::value(&old)),
            Edit::set(
                &["bindings", BINDING, "data", "x-note"],
                sdk::value(&json!("authored")),
            ),
        ],
    );
    let before: Value = serde_json_compat::from_str(&earlier.value().text()).unwrap();

    // A call refuses the empty value before the binding is pulled again.
    invoke(
        BindingRequest::new(earlier.clone(), BINDING),
        &json!({"need": "x", "q": ""}),
    )
    .await
    .empty("/q", ("input", "/q"));

    // The pull proposes the input with the rule and leaves the binding data as it was.
    let (result, pulled) = report(earlier).await;
    let found = entry(&result);
    assert_eq!(found["status"], "stale", "{result}");
    assert_eq!(found["change"], "breaking", "{found}");
    assert!(found["proposal"].get("data").is_none(), "{found}");
    let proposed = &found["proposal"]["input"]["properties"];
    assert_eq!(*proposed, input["properties"], "{found}");
    let held: Value = serde_json_compat::from_str(&pulled.text()).unwrap();
    let data = &held["bindings"][BINDING]["data"];
    assert_eq!(*data, before["bindings"][BINDING]["data"], "{held}");
    assert_eq!(data["x-note"], "authored");
}

/// A literal pair of the Paths key without a value is sent only where the effective declaration
/// of that name allows it, as a value from the caller is (OA20-024).
#[tokio::test]
async fn an_empty_literal_pair_needs_the_permission_too() {
    for key in ["/search?q=", "/search?q", "/search?z=1&q="] {
        for (permission, sent) in [(None, 0), (Some(false), 0), (Some(true), 1)] {
            let mut parameter = json!({"name": "q", "in": "query", "type": "string"});
            if let Some(permission) = permission {
                parameter["allowEmptyValue"] = json!(permission);
            }
            let api = json!({
                "swagger": "2.0",
                "info": {"title": "Search", "version": "1"},
                "host": "api.example.test",
                "basePath": "/v1",
                "schemes": ["https"],
                "paths": {key: {"get": {
                    "parameters": [parameter],
                    "responses": {"204": {"description": "empty"}}
                }}}
            });
            let binding = json!({"path": key, "method": "get"});
            let call = invoke(
                sdk::request(KIND_20, &data(&api), &binding, None),
                &json!({}),
            )
            .await;
            assert_eq!(
                call.sent.len(),
                sent,
                "{key} {permission:?}: {}",
                call.explain()
            );
            if sent == 0 {
                let why = call.refused("parameter-value-unsendable");
                assert_eq!(why.class(), Some(RefusalClass::CannotBeSent), "{why}");
            } else {
                assert!(call.sent[0].target.contains("q"), "{}", call.explain());
            }
        }
    }
}
