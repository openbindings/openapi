//! Swagger 2.0 `formData` parameters: what a form sends, what is refused before a request,
//! and what a pull writes (OA20-018 to OA20-020, OA20-024, OA20-029).
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;

use openbindings_openapi::{KIND_20, KIND_31, OpenApi, Options, Preflight};
use serde_json_compat::{Value, json};

const FORM: &str = "application/x-www-form-urlencoded";
const PARTS: &str = "multipart/form-data";

/// One `post /items` with these parameters, under the operation's `consumes` if given.
fn api(parameters: Value, consumes: Option<Value>) -> Value {
    let mut api = json!({"swagger":"2.0","info":{"title":"Forms","version":"1"},
        "host":"api.example.test","schemes":["https"],"paths":{"/items":{"post":{
            "operationId":"send","parameters":parameters,
            "responses":{"204":{"description":"Done"}}}}}});
    if let Some(consumes) = consumes {
        api["paths"]["/items"]["post"]["consumes"] = consumes;
    }
    api
}
fn text(name: &str) -> Value {
    json!({"name":name,"in":"formData","type":"string"})
}
fn file(name: &str) -> Value {
    json!({"name":name,"in":"formData","type":"file"})
}
fn multi(name: &str) -> Value {
    json!({"name":name,"in":"formData","type":"array","items":{"type":"string"},
        "collectionFormat":"multi"})
}
fn with(mut declaration: Value, more: Value) -> Value {
    for (name, value) in more.as_object().unwrap() {
        declaration[name] = value.clone();
    }
    declaration
}
fn binding(more: Value) -> Value {
    with(json!({"path":"/items","method":"post"}), more)
}

/// The `Content-Type` and body of the one request sent.
async fn sent(api: &Value, binding: &Value, input: &Value) -> (Option<String>, String) {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_20, &sdk::source_data(api, None), binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let why = why.map(|why| why.to_string());
    assert!(result.is_ok(), "{binding} {input}: {why:?}");
    let sent = seen.take();
    assert_eq!(sent.len(), 1);
    let media = sent[0].header("content-type").map(str::to_owned);
    (media, sent[0].body.clone().unwrap_or_default())
}
async fn refused(api: &Value, binding: &Value, input: Value, code: &str) {
    sdk::assert_refused(KIND_20, api, binding, &input, code).await;
}
/// The class and message of a refusal, after which nothing was sent.
async fn why(api: &Value, binding: &Value, input: Value) -> (String, String) {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_20, &sdk::source_data(api, None), binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    assert!(result.is_err() && seen.borrow().is_empty(), "{input}");
    let why = why.expect("a reason");
    let why = sdk::openapi(&why);
    let class = why.class().map_or("", |class| class.as_str());
    (class.to_owned(), why.to_string())
}
/// The parts of `multipart/form-data` content, each with its closing line break.
fn parts((media, body): (Option<String>, String)) -> Vec<String> {
    let media = media.unwrap();
    let boundary = media
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let mut parts: Vec<_> = body
        .split(&format!("--{boundary}"))
        .map(|part| part.strip_prefix("\r\n").unwrap_or(part).to_owned())
        .filter(|part| !part.is_empty())
        .collect();
    assert_eq!(parts.pop().as_deref().map(str::trim_end), Some("--"));
    parts
}

#[tokio::test]
async fn a_url_encoded_form_is_written_in_the_declared_order() {
    let mut api = api(
        json!([
            text("label"),
            multi("tags"),
            {"name":"sizes","in":"formData","type":"array","items":{"type":"integer"}},
            {"name":"count","in":"formData","type":"number"}
        ]),
        Some(json!([FORM])),
    );
    let native = binding(json!({}));
    let input = json!({"formData":{"count":1.5,"label":"a b&ü\nc\rd\r\n*","sizes":[1,2],
        "tags":["x","y z"]}});
    let body = "label=a+b%26%C3%BC%0D%0Ac%0D%0Ad%0D%0A*&tags=x&tags=y+z&sizes=1%2C2&count=1.5";
    let form = Some(FORM.to_owned());
    assert_eq!(
        sent(&api, &native, &input).await,
        (form.clone(), body.into())
    );
    // A Path Item's parameter comes first, and keeps its place when the operation repeats it.
    api["paths"]["/items"]["parameters"] = json!([text("first"), text("count")]);
    let input = json!({"formData":{"label":"l","count":2,"first":"f"}});
    let (_, body) = sent(&api, &native, &input).await;
    assert_eq!(body, "first=f&count=2&label=l");
    // An empty form is content. No form is none.
    let empty = sent(&api, &native, &json!({"formData":{}})).await;
    assert_eq!(empty, (form, String::new()));
    let none = sent(&api, &native, &json!({})).await;
    assert_eq!(none, (None, String::new()));
}

#[tokio::test]
async fn a_multipart_form_carries_files_with_their_names_and_types() {
    let api = api(
        json!([text("note"), file("photo"), file("raw"), multi("tags")]),
        Some(json!([PARTS])),
    );
    let input = json!({"formData":{"raw":"Qg==","photo":"QUI=","tags":["a","b"],"note":"ü"},
        "filename":{"photo":"plan 1.png","raw":null}});
    let rule = binding(json!({"partMedia":{"photo":"image/png"}}));
    let head = |name: &str| format!("Content-Disposition: form-data; name=\"{name}\"");
    assert_eq!(
        parts(sent(&api, &rule, &input).await),
        [
            format!("{}\r\n\r\nü\r\n", head("note")),
            format!(
                "{}; filename=\"plan 1.png\"\r\nContent-Type: image/png\r\n\r\nAB\r\n",
                head("photo")
            ),
            format!(
                "{}; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\nB\r\n",
                head("raw")
            ),
            format!("{}\r\n\r\na\r\n", head("tags")),
            format!("{}\r\n\r\nb\r\n", head("tags")),
        ]
    );
    // A map, a map whose rest is the form, and the expression that means the same agree.
    let input = json!({"note":"n","photo":"QUI=","name":"p.png"});
    let mut seen = Vec::new();
    for rule in [
        json!({"formData":{"note":"note","photo":"photo"},"filename":{"photo":"name"}}),
        json!({"formData":"*","filename":{"photo":"name"}}),
        json!(r#"{"formData":{"note":note,"photo":photo},"filename":{"photo":name}}"#),
    ] {
        let rule = binding(json!({"input":rule}));
        seen.push(parts(sent(&api, &rule, &input).await));
    }
    assert!(seen[0][1].contains("filename=\"p.png\""), "{seen:?}");
    assert!(seen.iter().all(|parts| *parts == seen[0]), "{seen:?}");
}

#[tokio::test]
async fn the_form_type_follows_consumes_the_files_and_media() {
    let texts = json!([text("a")]);
    let files = json!([text("a"), file("f")]);
    let a = json!({"formData":{"a":"1"}});
    let f = json!({"formData":{"a":"1","f":"QUI="}});
    let both = Some(json!([FORM, PARTS]));
    let none = binding(json!({}));
    for (parameters, consumes, input, media) in [
        (&texts, None, &a, FORM),
        (&files, None, &a, PARTS),
        (&files, Some(json!([])), &a, PARTS),
        (&texts, Some(json!(["application/json", FORM])), &a, FORM),
        (&texts, Some(json!(["application/*"])), &a, FORM),
        (&files, Some(json!(["multipart/*"])), &a, PARTS),
        (&files, both.clone(), &f, PARTS),
        (&files, Some(json!([FORM])), &f, FORM),
    ] {
        let api = api(parameters.clone(), consumes.clone());
        let (given, _) = sent(&api, &none, input).await;
        let given = given.unwrap();
        assert_eq!(given.split(';').next(), Some(media), "{consumes:?}");
    }
    // Both types and no file: only `media` chooses.
    let two = api(files.clone(), both);
    refused(&two, &none, a.clone(), "request-media-unchosen").await;
    for media in [FORM, PARTS] {
        let (given, _) = sent(&two, &binding(json!({"media":media})), &a).await;
        assert!(given.unwrap().starts_with(media));
    }
    // Entries of neither type admit no form.
    let json = api(texts.clone(), Some(json!(["application/json"])));
    assert_eq!(why(&json, &none, a.clone()).await.0, "cannotBeSent");
    // `media` is judged when content is sent, and only then.
    let encoded = api(texts, Some(json!([FORM])));
    for media in [PARTS, "application/json"] {
        let rule = binding(json!({"media":media}));
        let (class, said) = why(&encoded, &rule, a.clone()).await;
        assert_eq!(class, "unusable", "{said}");
        assert_eq!(sent(&encoded, &rule, &json!({})).await.0, None);
    }
    // In URL-encoded content a file is its Base64 text.
    let (_, body) = sent(&api(files, Some(json!([FORM]))), &none, &f).await;
    assert_eq!(body, "a=1&f=QUI%3D");
}

#[tokio::test]
async fn a_form_that_cannot_be_sent_is_refused_before_a_request() {
    let native = binding(json!({}));
    let form = api(
        json!([
            with(text("need"), json!({"required":true})),
            text("plain"),
            with(text("blank"), json!({"allowEmptyValue":true})),
            multi("many"),
            {"name":"joined","in":"formData","type":"array","items":{"type":"string"}},
            {"name":"untyped","in":"formData"}
        ]),
        Some(json!([FORM])),
    );
    let value = "parameter-value-unsendable";
    for (more, code) in [
        (json!({"plain":""}), value),
        (json!({"plain":null}), value),
        (json!({"plain":{}}), value),
        (json!({"plain":["a"]}), value),
        (json!({"many":[]}), value),
        (json!({"many":["a",""]}), value),
        (json!({"many":{}}), value),
        (json!({"many":""}), value),
        (json!({"joined":["a,b"]}), value),
        (json!({"joined":"a,b"}), value),
        (json!({"joined":[""]}), value),
        (json!({"other":"a"}), "parameter-undeclared"),
        (json!({"untyped":"a"}), "parameter-unsendable"),
    ] {
        let input = json!({"formData":with(json!({"need":"n"}), more)});
        refused(&form, &native, input, code).await;
    }
    let absent = "parameter-required-absent";
    refused(&form, &native, json!({}), absent).await;
    refused(&form, &native, json!({"formData":{}}), absent).await;
    // One value for an array parameter is one item (OA20-023).
    let one = json!({"formData":{"need":"n","many":"a b","joined":7}});
    assert_eq!(
        sent(&form, &native, &one).await.1,
        "need=n&many=a+b&joined=7"
    );
    // An array inside one is joined by its own format (OA20-022).
    let inner = json!({"type":"array","collectionFormat":"pipes","items":{"type":"string"}});
    let nested = json!([
        {"name":"joined","in":"formData","type":"array","items":inner},
        {"name":"many","in":"formData","type":"array","items":inner,"collectionFormat":"multi"}
    ]);
    let input = json!({"formData":{"joined":[["a","b"],["c"]],"many":[["d","e"],"f"]}});
    let form_of = |media: &str| api(nested.clone(), Some(json!([media])));
    assert_eq!(
        sent(&form_of(FORM), &native, &input).await.1,
        "joined=a%7Cb%2Cc&many=d%7Ce&many=f"
    );
    let written = parts(sent(&form_of(PARTS), &native, &input).await);
    assert_eq!(written.len(), 3);
    for (part, text) in written.iter().zip(["a|b,c", "d|e", "f"]) {
        assert!(format!("{part:?}").contains(text), "{part:?}");
    }
    for given in [json!([["a,b"]]), json!([[["a"]]]), json!([[]])] {
        let input = json!({"formData":{"joined":given}});
        refused(&form_of(FORM), &native, input, value).await;
    }
    let blank = json!({"formData":{"need":"n","blank":""}});
    assert_eq!(sent(&form, &native, &blank).await.1, "need=n&blank=");

    let files = api(json!([text("a"), file("f")]), Some(json!([PARTS])));
    let empty = why(&files, &native, json!({"formData":{}})).await;
    assert_eq!(empty.0, "cannotBeSent", "{}", empty.1);
    for given in [json!("QUI"), json!("Q UI="), json!(7), json!(null)] {
        let input = json!({"formData":{"f":given}});
        let (class, said) = why(&files, &native, input).await;
        assert_eq!(class, "cannotBeSent", "{said}");
    }
    // A file of no octets is a part, and an empty value in URL-encoded content.
    let none = json!({"formData":{"f":""}});
    assert_eq!(parts(sent(&files, &native, &none).await).len(), 1);
    let encoded = api(json!([file("f")]), Some(json!([FORM])));
    refused(&encoded, &native, none, value).await;
}

#[tokio::test]
async fn names_and_part_types_belong_to_files_of_multipart_content() {
    let form = api(
        json!([text("a"), file("f"), file("g")]),
        Some(json!([PARTS])),
    );
    let native = binding(json!({}));
    for (names, said) in [
        (json!({"a":"x"}), "no formData parameter of type file"),
        (json!({"other":"x"}), "no formData parameter of type file"),
        (json!({"g":"x"}), "no value for that parameter"),
        (json!({"f":["x"]}), "takes one string"),
        (json!({"f":"a\"b"}), r#"write \" and \\"#),
    ] {
        let input = json!({"formData":{"a":"1","f":"QUI="},"filename":names});
        refused(&form, &native, input.clone(), "file-name-unsendable").await;
        let (class, message) = why(&form, &native, input).await;
        assert_eq!(class, "cannotBeSent");
        assert!(message.contains(said), "{message}");
    }
    let supplied = json!({"formData":{"f":"QUI="}});
    let encoded = api(json!([file("f")]), Some(json!([FORM])));
    let named = with(supplied.clone(), json!({"filename":{"f":"x"}}));
    refused(&encoded, &native, named, "file-name-unsendable").await;
    for (api, rule) in [
        (&form, json!({"partMedia":{"a":"text/csv"}})),
        (&form, json!({"partMedia":{"other":"text/csv"}})),
        (&encoded, json!({"partMedia":{"f":"image/png"}})),
    ] {
        let rule = binding(rule);
        let (class, message) = why(api, &rule, supplied.clone()).await;
        assert_eq!(class, "unusable", "{message}");
        assert_eq!(sent(api, &rule, &json!({})).await.0, None);
    }
    for (api, map) in [
        (&form, json!({"formData":"*","filename":{"a":"name"}})),
        (&encoded, json!({"formData":"*","filename":{"f":"name"}})),
    ] {
        let rule = binding(json!({"input":map}));
        refused(api, &rule, json!({"f":"QUI="}), "member-map-unusable").await;
    }
}

#[tokio::test]
async fn a_form_slot_needs_a_form_and_a_form_no_body() {
    let bare = api(json!([]), None);
    let form = api(json!([text("a")]), Some(json!([FORM])));
    let slot = binding(json!({"input":{"formData":{"a":"a"}}}));
    let rest = binding(json!({"input":{"formData":"*"}}));
    for rule in [&slot, &rest] {
        refused(&bare, rule, json!({}), "member-map-unusable").await;
    }
    // The rest gives the form every other member, and it declares no such parameter.
    refused(&form, &rest, json!({"b":"1"}), "parameter-undeclared").await;
    let (media, _) = sent(&form, &rest, &json!({})).await;
    assert_eq!(media.as_deref(), Some(FORM));
    // A slot whose member is absent gives no form.
    assert_eq!(sent(&form, &slot, &json!({})).await.0, None);
    let native = binding(json!({}));
    refused(&bare, &native, json!({"formData":{}}), "body-undeclared").await;
    refused(&form, &native, json!({"body":{"a":"1"}}), "body-undeclared").await;
    let constant = binding(json!({"input":{"formData":{"a":{"const":"fixed"}}}}));
    assert_eq!(sent(&form, &constant, &json!({})).await.1, "a=fixed");
    // Both a body and a form make the target unusable.
    let mixed = api(
        json!([text("a"), {"name":"b","in":"body","schema":{}}]),
        Some(json!([FORM])),
    );
    let (class, said) = why(&mixed, &native, json!({})).await;
    assert_eq!(class, "unusable", "{said}");
    assert!(
        said.contains("a body parameter beside formData parameters"),
        "{said}"
    );
    let two = api(
        json!([{"name":"a","in":"body","schema":{}}, {"name":"b","in":"body","schema":{}}]),
        None,
    );
    let (class, said) = why(&two, &native, json!({})).await;
    assert_eq!(class, "unusable", "{said}");
    assert!(said.contains("two body parameters"), "{said}");
    let untyped = api(json!([{"name":"payload","in":"body"}]), None);
    let (class, said) = why(&untyped, &native, json!({"body":{"a":1}})).await;
    assert_eq!(class, "unusable", "{said}");
    assert!(
        said.contains("The body parameter \"payload\" declares no schema"),
        "{said}"
    );
    // The member is this kind's alone.
    let other = json!({"openapi":"3.1.0","info":{"title":"t","version":"1"},
        "servers":[{"url":"https://api.example.test"}],
        "paths":{"/items":{"post":{"responses":{"204":{"description":"Done"}}}}}});
    sdk::assert_refused(KIND_31, &other, &slot, &json!({}), "binding-data-invalid").await;
}

#[tokio::test]
async fn a_form_counts_against_the_body_limit_to_the_octet() {
    let native = binding(json!({}));
    for (parameters, consumes, input) in [
        (json!([text("a")]), FORM, json!({"formData":{"a":"x y"}})),
        (json!([file("a")]), PARTS, json!({"formData":{"a":"QUI="}})),
    ] {
        let api = api(parameters, Some(json!([consumes])));
        let (_, body) = sent(&api, &native, &input).await;
        for (limit, fits) in [(body.len(), true), (body.len() - 1, false)] {
            let mut options = Options::default();
            options.limits.body_bytes = limit;
            let seen = wire::Seen::default();
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(wire::host(seen.clone()));
            let request = sdk::request(KIND_20, &sdk::source_data(&api, None), &native, None);
            let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
            let why = why.map(|why| why.to_string());
            assert_eq!(result.is_ok(), fits, "{consumes} {limit}: {why:?}");
            assert_eq!(seen.borrow().len(), usize::from(fits));
        }
    }
}

const KEY: &str = "send.api";

async fn pulled(api: &Value) -> (Value, Value) {
    let data = sdk::source_data(api, None);
    let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data).await;
    let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&pulled.result)["report"].clone();
    (
        serde_json_compat::from_str(&pulled.text()).unwrap(),
        report["added"][0].clone(),
    )
}
async fn refresh(document: &Value) -> Value {
    let document = sdk::conformant(&document.to_string());
    let result = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE).await;
    let result = result.unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&result.result)["report"].clone();
    report["existing"].as_array().unwrap()[0].clone()
}

#[tokio::test]
async fn a_pull_writes_a_form_a_call_can_send() {
    let parameters = json!([
        with(text("title"), json!({"required":true,"maxLength":9,"description":"Its title"})),
        with(text("mode"), json!({"required":true,"enum":["add"]})),
        with(file("photo"), json!({"description":"A picture"})),
        {"name":"title","in":"query","type":"string"}
    ]);
    let api = api(parameters, Some(json!([FORM, PARTS])));
    let (mut document, added) = pulled(&api).await;
    let input = document["operations"]["send"]["input"].clone();
    let title = &input["properties"]["formData_title"];
    assert_eq!(title["maxLength"], 9, "{input}");
    assert_eq!(title["minLength"], 1, "{input}");
    assert_eq!(title["description"], "Its title");
    let photo = json!({"type":"string","contentEncoding":"base64","description":"A picture"});
    assert_eq!(input["properties"]["photo"], photo);
    assert_eq!(input["required"], json!(["formData_title"]));
    let data = document["bindings"][KEY]["data"].clone();
    assert_eq!(
        data,
        json!({"path":"/items","method":"post","input":{
            "query":{"title":"title"},
            "formData":{"title":"formData_title","mode":{"const":"add"},"photo":"photo"}}})
    );
    let given = json!({"formData_title":"t","photo":"QUI="});
    assert_eq!(parts(sent(&api, &data, &given).await).len(), 3);
    // Only the author can choose the type of a form without the file (OA20-045).
    let bare = json!({"formData_title":"t"});
    refused(&api, &data, bare, UNCHOSEN).await;
    assert!(told(&added).contains("a form without a file"), "{added}");

    // The report shows how to name the file, and doing what it says names it.
    let said: Vec<_> = (added["lossy"].as_array().into_iter().flatten())
        .filter(|note| note["reasonCode"] == "openbindings.openapi.file-name-not-given")
        .map(|note| note["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        said,
        [
            "The multipart member \"photo\" is sent as a file with filename=\"blob\" in its Content-Disposition. To send the file's own name, add the member \"filename_photo\", a string, to the operation's input, and \"filename\": {\"photo\": \"filename_photo\"} beside \"formData\" in the binding's input (OA31-136). A quotation mark or a backslash in a name needs a backslash before it."
        ]
    );
    document["operations"]["send"]["input"]["properties"]["filename_photo"] =
        json!({"type":"string"});
    document["bindings"][KEY]["data"]["input"]["filename"] = json!({"photo":"filename_photo"});
    let given = with(given, json!({"filename_photo":"p.png"}));
    let sent = parts(sent(&api, &document["bindings"][KEY]["data"], &given).await);
    assert!(sent[2].contains("filename=\"p.png\""), "{sent:?}");
    let row = refresh(&document).await;
    assert_eq!(row["status"], "current", "{row}");
}

const UNCHOSEN: &str = "request-media-unchosen";
/// What an added row says of the form's type.
fn told(added: &Value) -> String {
    let code = format!("openbindings.openapi.{UNCHOSEN}");
    let notes = added["lossy"].as_array().into_iter().flatten();
    let mut said = notes.filter(|note| note["reasonCode"] == code.as_str());
    said.next().map_or(String::new(), |note| note.to_string())
}

/// Where every call would have to choose the form's type, check refuses and pull leaves the
/// operation out, both naming the `consumes` entries, until the author's `media` chooses.
#[tokio::test]
async fn a_required_form_whose_type_is_open_waits_for_media() {
    let need = || with(text("need"), json!({"required":true}));
    let both = json!([FORM, PARTS]);
    for consumes in [json!(["application/json"]), both.clone()] {
        let api = api(json!([need()]), Some(consumes.clone()));
        let data = sdk::source_data(&api, None);
        let request = sdk::request(KIND_20, &data, &binding(json!({})), None);
        let checked = sdk::checked_preflight(&OpenApi::default(), &request).unwrap();
        let Preflight::Refused(why) = checked else {
            panic!("{consumes}: {checked:?}");
        };
        assert_eq!(why.code(), UNCHOSEN, "{why}");
        let pulled = sdk::pull_new(&OpenApi::default(), KIND_20, &data).await;
        let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
        assert!(sdk::added(&pulled.result).is_empty(), "{consumes}");
        let omitted = &sdk::result_json(&pulled.result)["report"]["omitted"][0];
        let code = format!("openbindings.openapi.{UNCHOSEN}");
        assert_eq!(omitted["reasonCode"], code.as_str(), "{omitted}");
        for entry in consumes.as_array().unwrap() {
            let entry = entry.as_str().unwrap();
            assert!(omitted["message"].as_str().unwrap().contains(entry));
        }
    }

    // A form that can stay away, or go with its file, keeps its operation and says so.
    for parameters in [json!([text("a")]), json!([need(), file("f")])] {
        let (document, added) = pulled(&api(parameters, Some(both.clone()))).await;
        assert!(document["bindings"][KEY]["data"].get("media").is_none());
        assert!(told(&added).contains(FORM), "{added}");
        assert_eq!(refresh(&document).await["status"], "current");
    }
    // One that always holds its file has one type.
    let always = with(file("f"), json!({"required":true}));
    let (_, added) = pulled(&api(json!([need(), always]), Some(both.clone()))).await;
    assert_eq!(told(&added), "");

    // A refresh writes no `media` of its own, and keeps the author's.
    let one = api(json!([need()]), Some(json!([FORM])));
    let (mut document, _) = pulled(&one).await;
    let open = api(json!([need()]), Some(both));
    document["sources"][sdk::SOURCE] = json!({"kind":KIND_20,"data":{"document":open}});
    let row = refresh(&document).await;
    assert_eq!(row["status"], "unassessed", "{row}");
    assert!(row["proposal"].get("data").is_none(), "{row}");
    document["bindings"][KEY]["data"]["media"] = json!(FORM);
    let row = refresh(&document).await;
    assert_eq!(row["status"], "current", "{row}");
}

/// An entry of `consumes` or `produces` that is no media type counts for nothing, and one listed
/// twice counts once (OA20-027, OA20-041).
#[tokio::test]
async fn an_entry_that_is_no_media_type_counts_for_nothing_and_a_repeated_one_once() {
    let native = binding(json!({}));
    let mut api = api(json!([text("a")]), Some(json!(["form", FORM, FORM])));
    api["produces"] = json!(["json"]);
    let (media, body) = sent(&api, &native, &json!({"formData":{"a":"1"}})).await;
    assert_eq!((media.as_deref(), body.as_str()), (Some(FORM), "a=1"));
}

#[tokio::test]
async fn a_refresh_follows_a_changed_form() {
    let before = api(json!([text("a"), file("f")]), Some(json!([PARTS])));
    let (mut document, _) = pulled(&before).await;
    let row = refresh(&document).await;
    assert_eq!(row["status"], "current", "{row}");
    assert!(document["bindings"][KEY]["data"].get("media").is_none());
    let source = |api: Value| json!({"kind":KIND_20,"data":{"document":api}});
    document["bindings"][KEY]["data"]["input"]["filename"] = json!({"f":{"const":"x.bin"}});

    // A new required field needs its slot, and the author's file name stays.
    let more = with(text("b"), json!({"required":true}));
    let grown = api(json!([text("a"), file("f"), more]), Some(json!([PARTS])));
    document["sources"][sdk::SOURCE] = source(grown);
    let row = refresh(&document).await;
    let input = &row["proposal"]["data"]["input"];
    assert_eq!(input["formData"]["b"], "b", "{row}");
    assert_eq!(input["filename"], json!({"f":{"const":"x.bin"}}), "{row}");

    // A form that no longer goes as multipart carries no name.
    let encoded = api(json!([text("a"), file("f")]), Some(json!([FORM])));
    document["sources"][sdk::SOURCE] = source(encoded);
    let row = refresh(&document).await;
    let input = &row["proposal"]["data"]["input"];
    assert_eq!(input["formData"]["f"], "f", "{row}");
    assert!(input.get("filename").is_none(), "{row}");

    // An author's rest slot is theirs, and stays.
    document["bindings"][KEY]["data"] =
        json!({"path":"/items","method":"post","input":{"formData":"*"}});
    document["sources"][sdk::SOURCE] = source(before);
    let row = refresh(&document).await;
    assert!(row["proposal"].get("data").is_none(), "{row}");
}

/// Where the only `consumes` entry is no media type, the binding's `media` names the form's type,
/// and without it the refusal names the entry and its place (OA20-027, OA20-029, OA31-033).
#[tokio::test]
async fn a_form_under_one_malformed_entry_takes_the_bindings_media() {
    let api = api(json!([text("a")]), Some(json!(["form"])));
    let input = json!({"formData": {"a": "x"}});
    let (class, said) = why(&api, &binding(json!({})), input.clone()).await;
    assert_eq!(class, "unusable", "{said}");
    for part in ["/paths/~1items/post/consumes", "\"form\"", FORM, PARTS] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let (media, body) = sent(&api, &binding(json!({"media": FORM})), &input).await;
    assert_eq!((media.as_deref(), body.as_str()), (Some(FORM), "a=x"));
    let (media, _) = sent(&api, &binding(json!({"media": PARTS})), &input).await;
    assert!(media.unwrap().starts_with(PARTS));
    refused(
        &api,
        &binding(json!({"media": "text/plain"})),
        input,
        "media-unmatched",
    )
    .await;
}
