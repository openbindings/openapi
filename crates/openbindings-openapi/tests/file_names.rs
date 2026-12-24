//! The names of a form's files (OA31-136): what reaches the wire, what is refused before a
//! request, and what a pull tells an author who has never read the kind's text.
#[path = "support/sdk.rs"]
mod sdk;
#[path = "support/wire.rs"]
mod wire;

use openbindings_openapi::{KIND_20, KIND_30, KIND_31, KIND_32, OpenApi, Options};
use serde_json_compat::{Value, json};

const FORM: &str = "multipart/form-data";
/// 3.1.0 and 3.1.1 take the reading of `format: binary` that the adapter frames itself.
const EDITIONS: [(&str, &str); 4] = [
    (KIND_30, "3.0.4"),
    (KIND_31, "3.1.0"),
    (KIND_31, "3.1.2"),
    (KIND_32, "3.2.0"),
];

/// An upload of one file, a list of files, a table and a note, under `media`.
fn api(version: &str, media: &str) -> Value {
    let binary = if version == "3.0.4" || version == "3.1.0" {
        json!({"type":"string","format":"binary"})
    } else {
        json!({"contentMediaType":"application/octet-stream"})
    };
    let schema = json!({"type":"object","properties":{
        "file":binary, "files":{"type":"array","items":binary},
        "table":{"type":"string"}, "note":{"type":"string"}, "styled":{"type":"string"}
    }});
    let mut content = json!({"schema":schema});
    if media == FORM {
        content["encoding"] = json!({"table":{"contentType":"text/csv"},"styled":{"style":"form"}});
    }
    json!({"openapi":version,"info":{"title":"Files","version":"1"},
        "servers":[{"url":"https://files.example.test"}],
        "paths":{"/files":{"post":{"operationId":"upload",
            "requestBody":{"content":{media:content}},
            "responses":{"204":{"description":"Done"}}}}}})
}

/// The parts of the one request sent, without what the boundary makes of them.
async fn parts(kind: &str, api: &Value, rule: Option<&Value>, input: &Value) -> Vec<String> {
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let mut binding = json!({"path":"/files","method":"post"});
    if let Some(rule) = rule {
        binding["input"] = rule.clone();
    }
    let request = sdk::request(kind, &sdk::source_data(api, None), &binding, None);
    let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    assert!(result.is_ok(), "{kind} {input}: {result:?} {why:?}");
    let sent = seen.take();
    assert_eq!(sent.len(), 1);
    let boundary = sent[0].header("content-type").unwrap();
    let boundary = boundary
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let body = sent[0].body.as_deref().unwrap();
    let mut parts: Vec<_> = body
        .split(&format!("--{boundary}"))
        .map(|part| part.trim_matches(['\r', '\n']).to_owned())
        .filter(|part| !part.is_empty())
        .collect();
    assert_eq!(parts.pop().as_deref(), Some("--"));
    parts
}

fn disposition(name: &str, filename: Option<&str>) -> String {
    let filename = filename.map_or(String::new(), |f| format!("; filename=\"{f}\""));
    format!("Content-Disposition: form-data; name=\"{name}\"{filename}\r\n")
}

#[tokio::test]
async fn a_given_name_goes_with_its_part_and_an_absent_one_changes_nothing() {
    for (kind, version) in EDITIONS {
        let api = api(version, FORM);
        let body = json!({"file":"QUI=","files":["Qg==",null,"Qw=="],"table":"a,b","note":"n"});
        let named = json!({"body":body,"filename":{
            "file":"plan.pdf","files":["résumé.pdf",null,null],"table":"usage.csv","note":null}});
        let got = parts(kind, &api, None, &named).await;
        let expected = [
            disposition("file", Some("plan.pdf")),
            disposition("files", Some("résumé.pdf")),
            disposition("files", Some("blob")),
            disposition("note", None),
            disposition("table", Some("usage.csv")),
        ];
        assert_eq!(got.len(), expected.len(), "{version}: {got:?}");
        for (got, expected) in got.iter().zip(&expected) {
            assert!(got.starts_with(expected), "{version}: {got:?}");
        }
        // The names change the dispositions alone.
        let bare = parts(kind, &api, None, &json!({"body":body})).await;
        let rest = |parts: &[String]| {
            (parts.iter())
                .map(|part| part.split_once("\r\n").unwrap().1.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(rest(&got), rest(&bare), "{version}");
        assert!(bare[0].starts_with(&disposition("file", Some("blob"))));
        assert!(bare[4].starts_with(&disposition("table", None)));

        // A name escaped as the refusal of an unescaped one says goes as it is.
        let escaped = json!({"body":{"file":"QUI="},"filename":{"file":r#"5\" \\ pipe.pdf"#}});
        let sent = parts(kind, &api, None, &escaped).await;
        assert!(sent[0].starts_with(&disposition("file", Some(r#"5\" \\ pipe.pdf"#))));

        // A map and the expression that means the same send the same parts, and a map whose
        // input leaves the name out gives none.
        let map = json!({"filename":{"file":"name","table":{"const":"fixed.csv"}},"body":"*"});
        let expression = json!(
            r#"{"filename":{"file":name,"table":"fixed.csv"},"body":{"file":file,"table":table}}"#
        );
        let input = json!({"file":"QUI=","table":"a,b","name":"plan.pdf"});
        let mapped = parts(kind, &api, Some(&map), &input).await;
        assert!(mapped[0].starts_with(&disposition("file", Some("plan.pdf"))));
        assert!(mapped[1].starts_with(&disposition("table", Some("fixed.csv"))));
        assert_eq!(
            mapped,
            parts(kind, &api, Some(&expression), &input).await,
            "{version}"
        );
        let unnamed = json!({"file":"QUI=","table":"a,b"});
        let mapped = parts(kind, &api, Some(&map), &unnamed).await;
        assert!(mapped[0].starts_with(&disposition("file", Some("blob"))));
    }
}

#[tokio::test]
async fn a_name_that_cannot_be_sent_refuses_the_call_and_says_why() {
    let native = json!({"path":"/files","method":"post"});
    let body = json!({"file":"QUI=","files":["Qg==",null],"styled":"s"});
    for (kind, version) in EDITIONS {
        let form = api(version, FORM);
        for (filename, said) in [
            (json!({"other":"a"}), "no value for that member"),
            (json!({"table":"a.csv"}), "no value for that member"),
            (json!({"styled":"a.txt"}), "sets style"),
            (json!({"file":["a"]}), "takes one string"),
            (json!({"files":"a"}), "an array of one name"),
            (json!({"files":["a"]}), "another number of items"),
            (json!({"files":["a","b"]}), "an item that is null"),
            (json!({"file":7}), "must be a string"),
            (json!({"files":["a",7]}), "must be a string"),
            (json!({"file":"a\"b"}), r#"write \" and \\"#),
            (json!({"file":"a\\b"}), "backslash"),
            (json!({"file":"ends\\"}), "backslash"),
            (json!({"file":"a\r\nX-Injected: 1"}), "control character"),
        ] {
            let input = json!({"body":body,"filename":filename});
            // OAS 3.0 ignores `style` in a multipart body, so that part takes a name (OA30-015).
            if version == "3.0.4" && said == "sets style" {
                let sent = parts(kind, &form, None, &input).await;
                let named = |part: &String| part.contains(r#"name="styled"; filename="a.txt""#);
                assert!(sent.iter().any(named), "{sent:?}");
                continue;
            }
            sdk::assert_refused(kind, &form, &native, &input, "file-name-unsendable").await;
            let seen = wire::Seen::default();
            let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
            let request = sdk::request(kind, &sdk::source_data(&form, None), &native, None);
            let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
            let why = why.expect("a reason");
            let message = sdk::openapi(&why).to_string();
            assert!(message.contains(said), "{version} {filename}: {message}");
        }
        let nobody = json!({"filename":{"file":"a"}});
        sdk::assert_refused(kind, &form, &native, &nobody, "file-name-unsendable").await;
        let ascii = json!({"body":{"_charset_":"US-ASCII","file":"QUI="},"filename":{"file":"é"}});
        sdk::assert_refused(kind, &form, &native, &ascii, "file-name-unsendable").await;
        let json = api(version, "application/json");
        let beside = json!({"body":{"file":"QUI="},"filename":{"file":"a"}});
        sdk::assert_refused(kind, &json, &native, &beside, "file-name-unsendable").await;
        // A slot there refuses every call, whatever its input.
        let slot = json!({"path":"/files","method":"post",
            "input":{"filename":{"file":"name"},"body":"*"}});
        let unnamed = json!({"file":"QUI="});
        sdk::assert_refused(kind, &json, &slot, &unnamed, "member-map-unusable").await;
    }
}

#[tokio::test]
async fn a_name_counts_against_the_body_limit_to_the_octet() {
    for (kind, version) in EDITIONS {
        let api = api(version, FORM);
        let input = json!({"body":{"file":"QUI=","table":"a"},
            "filename":{"file":"x".repeat(300),"table":"é.csv"}});
        let sent = parts(kind, &api, None, &input).await;
        // Each part's own octets, its delimiter and line breaks, and the closing delimiter.
        let length: usize = sent
            .iter()
            .map(|part| part.len() + 2 + 33 + 4)
            .sum::<usize>()
            + 39;
        for (limit, fits) in [(length, true), (length - 1, false)] {
            let mut options = Options::default();
            options.limits.body_bytes = limit;
            let seen = wire::Seen::default();
            let provider = OpenApi::new(options)
                .unwrap()
                .with_transport(wire::host(seen.clone()));
            let binding = json!({"path":"/files","method":"post"});
            let request = sdk::request(kind, &sdk::source_data(&api, None), &binding, None);
            let (result, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
            assert_eq!(result.is_ok(), fits, "{version} {limit}: {why:?}");
            assert_eq!(seen.borrow().len(), usize::from(fits));
        }
    }
}

const KEY: &str = "upload.api";

async fn first_pull(kind: &str, api: &Value) -> (Value, Vec<String>) {
    let data = sdk::source_data(api, None);
    let pulled = sdk::pull_new(&OpenApi::default(), kind, &data).await;
    let pulled = pulled.unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&pulled.result)["report"].clone();
    let said = (report["added"].as_array().unwrap()[0]["lossy"].as_array())
        .into_iter()
        .flatten()
        .filter(|note| note["reasonCode"] == "openbindings.openapi.file-name-not-given")
        .map(|note| note["message"].as_str().unwrap().to_owned())
        .collect();
    (serde_json_compat::from_str(&pulled.text()).unwrap(), said)
}

async fn refresh(document: &Value) -> Value {
    let document = sdk::conformant(&document.to_string());
    let result = sdk::pull_document(&OpenApi::default(), document, sdk::SOURCE).await;
    let result = result.unwrap_or_else(|_| panic!("the pull completes"));
    let report = sdk::result_json(&result.result)["report"].clone();
    report["existing"].as_array().unwrap()[0].clone()
}

#[tokio::test]
async fn a_pull_shows_the_slot_and_following_it_names_the_file() {
    for (kind, version) in EDITIONS {
        let api = api(version, FORM);
        let (mut document, said) = first_pull(kind, &api).await;
        assert_eq!(
            said,
            [
                "The multipart member \"file\" is sent as a file with filename=\"blob\" in its Content-Disposition. To send the file's own name, add the member \"filename_file\", a string, to the operation's input, and \"filename\": {\"file\": \"filename_file\"} beside \"body\" in the binding's input (OA31-136). A quotation mark or a backslash in a name needs a backslash before it.",
                "The multipart member \"files\" is sent as files, each with filename=\"blob\" in its Content-Disposition. To send the files' own names, add the member \"filename_files\", an array of one string or null per file, to the operation's input, and \"filename\": {\"files\": \"filename_files\"} beside \"body\" in the binding's input (OA31-136). A quotation mark or a backslash in a name needs a backslash before it.",
                "The multipart member \"table\" is sent as a file without a filename in its Content-Disposition. To send the file's own name, add the member \"filename_table\", a string, to the operation's input, and \"filename\": {\"table\": \"filename_table\"} beside \"body\" in the binding's input (OA31-136). A quotation mark or a backslash in a name needs a backslash before it.",
            ],
            "{version}"
        );
        // Do what it says.
        document["operations"]["upload"]["input"]["properties"]["filename_file"] =
            json!({"type":"string"});
        let binding = &mut document["bindings"][KEY];
        binding["data"]["input"]["filename"] = json!({"file":"filename_file"});
        let rule = binding["data"]["input"].clone();
        let input = json!({"payload":{"file":"QUI="},"filename_file":"plan.pdf"});
        let sent = parts(kind, &api, Some(&rule), &input).await;
        assert!(sent[0].starts_with(&disposition("file", Some("plan.pdf"))));
        let row = refresh(&document).await;
        assert_eq!(row["status"], "current", "{version}: {row}");
    }
}

#[tokio::test]
async fn a_pull_offers_a_name_for_each_encoded_file_and_for_no_styled_member() {
    for (kind, version) in EDITIONS {
        let encoded = |coding: &str| match version {
            "3.0.4" => json!({"type":"string","format":"byte"}),
            _ => json!({"type":"string","contentEncoding":coding}),
        };
        let mut api = api(version, FORM);
        api["paths"]["/files"]["post"]["requestBody"]["content"][FORM] = json!({
            "schema":{"type":"object","properties":{
                "bare":encoded("base64"), "list":{"type":"array","items":encoded("base64")},
                "note":encoded("base64"), "photo":encoded("base64"),
                "styled":encoded("binary"), "styled64":encoded("base64"), "table":encoded("base64")
            }},
            "encoding":{
                "note":{"contentType":"text/plain"}, "photo":{"contentType":"image/png"},
                "styled":{"style":"form"}, "styled64":{"style":"form"},
                "table":{"contentType":"text/csv"}
            }
        });
        let (_, said) = first_pull(kind, &api).await;
        let said: Vec<_> = said
            .iter()
            .map(|said| said.split(" in its Content-Disposition").next().unwrap())
            .collect();
        let file = |name: &str| {
            format!("The multipart member \"{name}\" is sent as a file with filename=\"blob\"")
        };
        let mut expected = vec![
            file("bare"),
            "The multipart member \"list\" is sent as files, each with filename=\"blob\"".into(),
            file("photo"),
        ];
        // OAS 3.0 ignores `style` in a multipart body (OA30-015).
        if version == "3.0.4" {
            expected.extend([file("styled"), file("styled64")]);
        }
        expected.push("The multipart member \"table\" is sent as a file without a filename".into());
        assert_eq!(said, expected, "{version}");

        // What it says is what a call sends, and each member it offers a name for takes one.
        let body = json!({"bare":"QQ==","list":["QQ=="],"note":"QQ==","photo":"QQ==",
            "styled":"QQ==","styled64":"QQ==","table":"QQ=="});
        let sent = parts(kind, &api, None, &json!({"body":body})).await;
        for (name, part) in body.as_object().unwrap().keys().zip(&sent) {
            let start = format!("The multipart member \"{name}\"");
            let said = expected.iter().find(|said| said.starts_with(&start));
            let blob = said.is_some_and(|said| said.contains("blob"));
            let expected = disposition(name, blob.then_some("blob"));
            assert!(part.starts_with(expected.trim_end()), "{version}: {part}");
            let given = if name == "list" {
                json!(["a"])
            } else {
                json!("a")
            };
            let named = json!({"body":body,"filename":{name:given}});
            if said.is_some() || name == "note" {
                let sent = parts(kind, &api, None, &named).await;
                let part = disposition(name, Some("a"));
                assert!(
                    sent.iter().any(|p| p.starts_with(&part)),
                    "{version}: {sent:?}"
                );
            } else {
                let native = json!({"path":"/files","method":"post"});
                sdk::assert_refused(kind, &api, &native, &named, "file-name-unsendable").await;
            }
        }
    }
}

#[tokio::test]
async fn a_refresh_keeps_the_names_while_the_form_can_carry_them() {
    for (kind, version) in EDITIONS {
        let (mut document, _) = first_pull(kind, &api(version, FORM)).await;
        document["operations"]["upload"]["input"]["properties"]["filename_file"] =
            json!({"type":"string"});
        let names = json!({"file":"filename_file"});
        document["bindings"][KEY]["data"]["input"]["filename"] = names.clone();
        let source = |api: Value| json!({"kind":kind,"data":{"document":api}});

        // A new required parameter needs a slot, and the names stay beside it.
        let mut grown = api(version, FORM);
        grown["paths"]["/files"]["post"]["parameters"] =
            json!([{"in":"query","name":"folder","required":true,"schema":{"type":"string"}}]);
        document["sources"][sdk::SOURCE] = source(grown);
        let row = refresh(&document).await;
        let input = &row["proposal"]["data"]["input"];
        assert_eq!(input["filename"], names, "{version}: {row}");
        assert!(input["query"]["folder"].is_string(), "{version}: {row}");

        // A body that is no longer a form carries no name, so the slot goes.
        document["sources"][sdk::SOURCE] = source(api(version, "application/json"));
        let row = refresh(&document).await;
        assert_ne!(row["status"], "current", "{version}: {row}");
        let data = &row["proposal"]["data"];
        assert!(data["input"].get("body").is_some(), "{version}: {row}");
        assert!(data["input"].get("filename").is_none(), "{version}: {row}");
    }
}

/// Swagger 2.0 has the member too (OA20-019, OA20-029), which the adapter does not support yet.
/// This body is JSON, which takes no name in any edition.
#[tokio::test]
async fn swagger_and_url_encoded_forms_take_no_name() {
    let swagger = json!({"swagger":"2.0","info":{"title":"Files","version":"1"},
        "host":"files.example.test","schemes":["https"],"paths":{"/files":{"post":{
            "operationId":"upload","consumes":["application/json"],
            "parameters":[{"in":"body","name":"body","schema":{"type":"object"}}],
            "responses":{"204":{"description":"Done"}}}}}});
    let native = json!({"path":"/files","method":"post"});
    let slot = json!({"path":"/files","method":"post",
        "input":{"filename":{"file":"name"},"body":"*"}});
    let input = json!({"body":{"file":"QUI="},"filename":{"file":"a"}});
    sdk::assert_refused(KIND_20, &swagger, &native, &input, "input-not-native").await;
    sdk::assert_refused(KIND_20, &swagger, &slot, &input, "binding-data-invalid").await;
    let seen = wire::Seen::default();
    let provider = OpenApi::default().with_transport(wire::host(seen.clone()));
    let request = sdk::request(KIND_20, &sdk::source_data(&swagger, None), &slot, None);
    let (_, why) = sdk::diagnosed(&provider, request, &[&input.to_string()]).await;
    let message = sdk::openapi(&why.expect("a reason")).to_string();
    assert!(
        message.contains("does not support filename for Swagger 2.0 yet"),
        "{message}"
    );
    assert!(first_pull(KIND_20, &swagger).await.1.is_empty());
    for (kind, version) in EDITIONS {
        let form = api(version, "application/x-www-form-urlencoded");
        assert!(first_pull(kind, &form).await.1.is_empty(), "{version}");
        let input = json!({"body":{"note":"n"},"filename":{"note":"a"}});
        sdk::assert_refused(kind, &form, &native, &input, "file-name-unsendable").await;
    }
}
