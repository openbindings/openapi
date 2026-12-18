#[path = "support/listener.rs"]
mod listener;
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{Cancellation, transport::PreparedRequest};
use openbindings::{ConformantDocument, JsonValue};
use openbindings_invocation::{
    BindingInvoker, CanActOnKind, CancellationToken, DefaultOperationInvoker, InvocationError,
    OperationRequest, OutputEvent,
};
use openbindings_openapi::OpenApi;
use std::{
    io::{Read, Write},
    net::TcpStream,
    thread,
    time::Duration,
};

pub struct Reply {
    pub method: &'static str,
    pub target: &'static str,
    pub request: Option<&'static str>,
    pub status: u16,
    pub body: &'static str,
}

#[tokio::test]
async fn crud_methods_and_empty_success_over_native_http() {
    for (version, kind) in [
        ("3.0.4", openbindings_openapi::KIND_30),
        ("3.1.2", openbindings_openapi::KIND_31),
    ] {
        let (origin, server) = server(vec![
            Reply {
                method: "PUT",
                target: "/records",
                request: Some(r#"{"n":9007199254740993}"#),
                status: 200,
                body: r#"{"n":9007199254740993}"#,
            },
            Reply {
                method: "PATCH",
                target: "/records",
                request: Some("null"),
                status: 202,
                body: "",
            },
            Reply {
                method: "DELETE",
                target: "/records",
                request: None,
                status: 204,
                body: "",
            },
            Reply {
                method: "DELETE",
                target: "/records",
                request: None,
                status: 205,
                body: "",
            },
        ]);
        use serde_json_compat::json;
        let body = json!({"required":true,"content":{"application/json":{"schema":{}}}});
        let source = json!({"openapi":version,"info":{"title":"Native CRUD","version":"1"},"servers":[{"url":origin}],"paths":{"/records":{
            "put":{"requestBody":body,"responses":{"200":{"description":"updated","content":{"application/json":{}}}}},
            "patch":{"requestBody":body,"responses":{"202":{"description":"accepted"}}},
            "delete":{"responses":{"204":{"description":"removed"},"205":{"description":"reset"}}}
        }}});
        let saved = json!({"openbindings":"0.2.0","operations":{"replace":{},"edit":{},"remove":{}},"sources":{"api":{"kind":kind,"data":{"document":source.to_string()}}},"bindings":{
            "replace":{"operation":"replace","source":"api","data":{"path":"/records","method":"put"}},
            "edit":{"operation":"edit","source":"api","data":{"path":"/records","method":"patch"}},
            "remove":{"operation":"remove","source":"api","data":{"path":"/records","method":"delete"}}
        }}).to_string();
        let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let client = client.clone();
                async move {
                    dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel)
                        .await
                }
            },
        );
        let interface = sdk::conformant(&saved);
        let invoker = sdk::operations(provider);
        assert_eq!(
            call(
                &invoker,
                &interface,
                "replace",
                r#"{"body":{"n":9007199254740993}}"#
            )
            .await
            .unwrap()
            .unwrap()
            .text(),
            r#"{"n":9007199254740993}"#
        );
        // This server labels the empty 202 as application/json.
        assert_eq!(
            call(&invoker, &interface, "edit", r#"{"body":null}"#)
                .await
                .unwrap_err()
                .code(),
            openbindings_openapi::CODE_RESPONSE
        );
        for _ in 0..2 {
            assert!(
                call(&invoker, &interface, "remove", "{}")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        server.join().unwrap();
    }
}

#[tokio::test]
async fn empty_gzip_labelled_responses_over_native_http() {
    use serde_json_compat::json;

    let cases = [
        ("/json", 200, ""),
        ("/empty", 200, ""),
        ("/json", 404, ""),
        ("/json", 503, ""),
        ("/json", 200, "{}"),
    ];
    for decode_gzip in [false, true] {
        let client = dynamic_openapi_client_reqwest::Client::builder()
            .decode_gzip(decode_gzip)
            .build()
            .unwrap();
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let client = client.clone();
                async move {
                    dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel)
                        .await
                }
            },
        );
        for encoding in ["", "Content-Encoding: gzip\r\n"] {
            let replies = cases.map(|(target, status, body)| Reply {
                method: "GET",
                target,
                request: None,
                status,
                body,
            });
            let (origin, server) = server_with_headers(replies.into(), encoding);
            let json_response = json!({"description":"JSON","content":{"application/json":{"schema":{"type":"object"}}}});
            let source = json!({"openapi":"3.1.2","info":{"title":"Responses","version":"1"},
            "servers":[{"url":origin}],"paths":{
                "/json":{"get":{"responses":{"200":json_response,"404":json_response}}},
                "/empty":{"get":{"responses":{"200":{"description":"Empty"}}}}
            }});
            let data = sdk::source_data(&source, None);
            for (path, status, body) in cases {
                let mut binding = json!({"path":path,"method":"get"});
                if status == 404 {
                    binding["failure"] = json!(["404"]);
                }
                let request = sdk::request(openbindings_openapi::KIND_31, &data, &binding, None);
                let (result, diagnostic) = sdk::diagnosed(&provider, request, &["{}"]).await;
                if status == 503 {
                    assert_eq!(
                        result.unwrap_err().code(),
                        openbindings_openapi::CODE_STATUS
                    );
                    let diagnostic = diagnostic.unwrap();
                    let response = sdk::openapi(&diagnostic).response().unwrap();
                    assert_eq!(response.content(), Some([].as_slice()));
                    assert_eq!(response.content_length(), Some(0));
                } else if body.is_empty() {
                    assert!(
                        result.is_err_and(|error| error.code() == openbindings_openapi::CODE_RESPONSE),
                        "{path} {status} {encoding:?} decode_gzip={decode_gzip}: {diagnostic:?}"
                    );
                } else if encoding.is_empty() {
                    assert_eq!(result.unwrap(), ["{}"]);
                } else {
                    // The bytes form JSON but cannot be decoded as gzip.
                    assert_eq!(
                        result.unwrap_err().code(),
                        openbindings_openapi::CODE_RESPONSE
                    );
                    assert!(diagnostic.unwrap().to_string().contains("OA31-120"));
                }
            }
            server.join().unwrap();
        }
    }
}

fn server(replies: Vec<Reply>) -> (String, thread::JoinHandle<()>) {
    server_with_headers(replies, "")
}

fn server_with_headers(
    replies: Vec<Reply>,
    headers: &'static str,
) -> (String, thread::JoinHandle<()>) {
    let listener = listener::bind();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (header, body) = request(&mut socket);
            assert_eq!(
                header.lines().next().unwrap(),
                format!("{} {} HTTP/1.1", reply.method, reply.target)
            );
            match reply.request {
                None => assert!(body.is_empty()),
                Some(expected) => assert_eq!(
                    serde_json_compat::from_slice::<serde_json_compat::Value>(&body).unwrap(),
                    serde_json_compat::from_str::<serde_json_compat::Value>(expected).unwrap()
                ),
            }
            let media = if reply.status == 204 {
                ""
            } else {
                "Content-Type: application/json\r\n"
            };
            write!(
                socket,
                "HTTP/1.1 {} Fixture\r\n{}{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.status,
                media,
                reply.body.len(),
                reply.body
            )
            .unwrap();
        }
    });
    (origin, handle)
}
fn request(socket: &mut TcpStream) -> (String, Vec<u8>) {
    let mut all = Vec::new();
    let end = loop {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        all.push(byte[0]);
        if all.ends_with(b"\r\n\r\n") {
            break all.len();
        }
        assert!(all.len() < 65536);
    };
    let head = String::from_utf8(all[..end].to_vec()).unwrap();
    let len = head
        .lines()
        .find_map(|s| {
            s.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0; len];
    socket.read_exact(&mut body).unwrap();
    (head, body)
}
/// The authored parcels document's text, its server at `origin`.
fn text(origin: &str) -> String {
    // Recorded harness substitution before both authoring routes. The source text
    // remains a text value; its exact large integer never passes through a JS number.
    include_str!("fixtures/parcels/parcels.obi.json")
        .replace("https://parcel.example.invalid", origin)
}
fn document(origin: &str) -> ConformantDocument {
    sdk::conformant(&text(origin))
}
type Invoker<P> = DefaultOperationInvoker<P>;
async fn call<P: BindingInvoker + CanActOnKind>(
    invoker: &Invoker<P>,
    interface: &ConformantDocument,
    name: &str,
    text: &str,
) -> Result<Option<JsonValue>, InvocationError> {
    let request = OperationRequest::operation(interface.clone(), name);
    // A refused send means stop sending; the terminal carries the actual failure.
    let (values, outcome) = sdk::operate(invoker, request, &[text]).await;
    outcome?;
    assert!(values.len() <= 1);
    Ok(values.first().map(|v| JsonValue::parse(v).unwrap()))
}
#[tokio::test]
async fn authored_bindings_make_real_http_calls_and_preserve_exact_values() {
    let (origin, server) = server(vec![
        Reply {
            method: "GET",
            target: "/api/parcels/box-7?parcelId=alias-9",
            request: None,
            status: 200,
            body: r#"{"parcelId":"box-7","tracking":9007199254740993}"#,
        },
        Reply {
            method: "POST",
            target: "/api/parcels",
            request: Some(r#"{"tracking":9007199254740993,"label":"雪"}"#),
            status: 201,
            body: r#"{"tracking":9007199254740993}"#,
        },
        Reply {
            method: "POST",
            target: "/api/parcels",
            request: None,
            status: 204,
            body: "",
        },
        Reply {
            method: "POST",
            target: "/api/parcels",
            request: Some("null"),
            status: 201,
            body: "null",
        },
        Reply {
            method: "GET",
            target: "/api/parcels/missing",
            request: None,
            status: 404,
            body: r#"{"error":"missing"}"#,
        },
    ]);
    let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let provider = OpenApi::default().with_transport(
        move |request: PreparedRequest, cancellation: Cancellation| {
            let client = client.clone();
            async move {
                dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancellation)
                    .await
            }
        },
    );
    let interface = document(&origin);
    let invoker = sdk::operations(provider);
    assert_eq!(
        call(
            &invoker,
            &interface,
            "lookup",
            r#"{"path":{"parcelId":"box-7"},"query":{"parcelId":"alias-9"}}"#
        )
        .await
        .unwrap()
        .unwrap()
        .get("tracking")
        .unwrap()
        .number_text(),
        Some("9007199254740993")
    );
    assert_eq!(
        call(
            &invoker,
            &interface,
            "create",
            r#"{"body":{"tracking":9007199254740993,"label":"雪"}}"#
        )
        .await
        .unwrap()
        .unwrap()
        .get("tracking")
        .unwrap()
        .number_text(),
        Some("9007199254740993")
    );
    assert!(
        call(&invoker, &interface, "create", "{}")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        call(&invoker, &interface, "create", r#"{"body":null}"#)
            .await
            .unwrap()
            .unwrap()
            .text(),
        "null"
    );
    let error = call(
        &invoker,
        &interface,
        "lookup",
        r#"{"path":{"parcelId":"missing"}}"#,
    )
    .await
    .unwrap_err();
    // The 404 and its body never reach the caller: no `failure` maps them, so the call
    // completes with the kind's status code.
    assert_eq!(error.code(), openbindings_openapi::CODE_STATUS);
    assert!(error.data().is_none());
    server.join().unwrap();
}
#[test]
fn native_provider_future_retains_send() {
    fn send<T: Send>(_: T) {}
    let provider = OpenApi::default().with_transport(|_: PreparedRequest, _: Cancellation| {
        std::future::ready(dynamic_openapi_client::Outcome::not_dispatched(
            dynamic_openapi_client::Diagnostic::new(
                dynamic_openapi_client::diagnostics::Code::HostCapability,
            ),
            false,
            None,
        ))
    });
    let invoker = sdk::operations(provider);
    let request = OperationRequest::operation(document("http://127.0.0.1:1"), "health");
    send(invoker.invoke(request, CancellationToken::new()));
}

#[tokio::test]
async fn pulled_reloaded_document_repeats_the_independent_wire_call() {
    let (origin, server) = server(vec![
        Reply {
            method: "GET",
            target: "/api/parcels/box-7?parcelId=alias-9",
            request: None,
            status: 200,
            body: r#"{"parcelId":"box-7","tracking":9007199254740993}"#,
        },
        Reply {
            method: "POST",
            target: "/api/parcels",
            request: Some(r#"{"tracking":9007199254740993,"label":"雪"}"#),
            status: 201,
            body: r#"{"tracking":9007199254740993}"#,
        },
    ]);
    let saved = {
        let authored = document(&origin);
        let entry = authored.source("authoredApi").unwrap();
        let provider = OpenApi::default();
        let fresh = sdk::conformant(&format!(
            r#"{{"openbindings":"0.2.0","name":"Saved API","operations":{{}},"sources":{{"consumerOwnedSource":{}}}}}"#,
            entry.value().text()
        ));
        let pulled = sdk::pull_document(&provider, fresh, "consumerOwnedSource")
            .await
            .ok()
            .unwrap();
        // Every schema the description declares is carried, so nothing is lossy.
        assert!(pulled.complete());
        assert!(pulled.lossless());
        pulled.text()
    };
    // All authoring owners are gone; a new provider loads a persisted document.
    let document = sdk::conformant(&saved);
    let target = |path: &str| {
        document
            .bindings()
            .unwrap()
            .into_iter()
            .find(|b| {
                b.data()
                    .unwrap()
                    .get("path")
                    .and_then(openbindings::JsonRef::as_str)
                    .as_deref()
                    == Some(path)
            })
            .unwrap()
    };
    let operation = target("/parcels/{parcelId}");
    let create = target("/parcels");
    let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let provider = OpenApi::default().with_transport(
        move |request: PreparedRequest, cancellation: Cancellation| {
            let client = client.clone();
            async move {
                dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancellation)
                    .await
            }
        },
    );
    let invoker = sdk::operations(provider);
    let output = call(
        &invoker,
        &document,
        &operation.operation_key(),
        // The path and query parameters share a name; the later location's is qualified.
        r#"{"parcelId":"box-7","query_parcelId":"alias-9"}"#,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        output.get("tracking").unwrap().number_text(),
        Some("9007199254740993")
    );
    let created = call(
        &invoker,
        &document,
        &create.operation_key(),
        r#"{"payload":{"tracking":9007199254740993,"label":"雪"}}"#,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        created.get("tracking").unwrap().number_text(),
        Some("9007199254740993")
    );
    server.join().unwrap();
}

#[tokio::test]
async fn cold_reloaded_mounts_use_supplied_reference_bases_on_real_http() {
    use openbindings_openapi::{KIND_31, Options, ResourceInput};
    fn options() -> Options {
        let mut o = Options::default();
        o.resources = vec![
            ResourceInput::at(
                "https://descriptions.example.invalid/fragments/parts.json",
                include_bytes!("fixtures/parcels/nested-parts.json").as_slice(),
            )
            .unwrap(),
            ResourceInput::at(
                "https://descriptions.example.invalid/fragments/parameters.json",
                include_bytes!("fixtures/parcels/nested-parameters.json").as_slice(),
            )
            .unwrap(),
        ];
        o
    }
    let (origin, server) = server(vec![
        Reply {
            method: "GET",
            target: "/api/mounted/box-7",
            request: None,
            status: 200,
            body: r#"{"parcelId":"box-7"}"#,
        },
        Reply {
            method: "GET",
            target: "/api/alternate/box-7",
            request: None,
            status: 200,
            body: r#"{"parcelId":"box-7"}"#,
        },
    ]);
    let saved = {
        let text = include_str!("fixtures/parcels/nested-entry.json")
            .replace("https://parcel.example.invalid", &origin);
        let data = serde_json_compat::json!({"document":text,"location":"https://descriptions.example.invalid/root.json"}).to_string();
        let provider = OpenApi::new(options()).unwrap();
        sdk::pull_new(&provider, KIND_31, &data)
            .await
            .ok()
            .unwrap()
            .text()
    };
    let doc = sdk::conformant(&saved);
    let bindings: Vec<_> = ["/mounted/{parcelId}", "/alternate/{parcelId}"]
        .into_iter()
        .map(|path| {
            doc.bindings()
                .unwrap()
                .into_iter()
                .find(|b| b.data().unwrap().get("path").unwrap().as_str().as_deref() == Some(path))
                .unwrap()
        })
        .collect();
    let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let provider = OpenApi::new(options()).unwrap().with_transport(
        move |request: PreparedRequest, cancel: Cancellation| {
            let client = client.clone();
            async move {
                dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel).await
            }
        },
    );
    let invoker = sdk::operations(provider);
    for binding in &bindings {
        assert_eq!(
            call(
                &invoker,
                &doc,
                &binding.operation_key(),
                r#"{"parcelId":"box-7"}"#
            )
            .await
            .unwrap()
            .unwrap()
            .get("parcelId")
            .unwrap()
            .as_str()
            .as_deref(),
            Some("box-7")
        );
    }
    server.join().unwrap();
    let no_resources = OpenApi::default().with_transport(|_: PreparedRequest, _: Cancellation| {
        panic!("missing resource must refuse before host entry");
        #[allow(unreachable_code)]
        std::future::ready(dynamic_openapi_client::Outcome::not_dispatched(
            dynamic_openapi_client::Diagnostic::new(
                dynamic_openapi_client::diagnostics::Code::HostCapability,
            ),
            false,
            None,
        ))
    });
    let invoker = sdk::operations(no_resources);
    assert_eq!(
        call(
            &invoker,
            &doc,
            &bindings[0].operation_key(),
            r#"{"parcelId":"box-7"}"#
        )
        .await
        .unwrap_err()
        .code(),
        "ERR_REFUSED"
    );
}

#[tokio::test]
async fn manual_mount_and_renamed_unicode_target_use_literal_locations() {
    use openbindings_openapi::{Options, ResourceInput};
    let (origin, server) = server(vec![
        Reply {
            method: "GET",
            target: "/api/mounted/box-7",
            request: None,
            status: 200,
            body: "null",
        },
        Reply {
            method: "GET",
            target: "/api/%E9%9B%AA~s/box-7?parcelId=alias-9",
            request: None,
            status: 200,
            body: "null",
        },
    ]);
    let doc = sdk::conformant(
        &include_str!("fixtures/parcels/mounted.obi.json")
            .replace("https://parcel.example.invalid", &origin),
    );
    let mut options = Options::default();
    options.resources = vec![
        ResourceInput::at(
            "https://descriptions.example.invalid/parts.json",
            include_bytes!("fixtures/parcels/parts.json").as_slice(),
        )
        .unwrap(),
    ];
    let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
    let host = move |request: PreparedRequest, cancel: Cancellation| {
        let client = client.clone();
        async move { dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel).await }
    };
    let provider = OpenApi::new(options).unwrap().with_transport(host.clone());
    assert!(
        call(
            &sdk::operations(provider),
            &doc,
            "lookup",
            r#"{"path":{"parcelId":"box-7"}}"#
        )
        .await
        .unwrap()
        .unwrap()
        .text()
            == "null"
    );
    // These names and the route are authored independently of synthesized naming.
    let renamed = text(&origin)
        .replace("/parcels/{parcelId}", "/%E9%9B%AA~s/{parcelId}")
        .replace("lookupBinding", "chosen_binding")
        .replace("authoredApi", "chosen_source")
        .replace("lookup", "chosen_operation");
    let renamed = sdk::conformant(&renamed);
    let invoker = sdk::operations(OpenApi::default().with_transport(host));
    assert!(
        call(
            &invoker,
            &renamed,
            "chosen_operation",
            r#"{"path":{"parcelId":"box-7"},"query":{"parcelId":"alias-9"}}"#
        )
        .await
        .unwrap()
        .unwrap()
        .text()
            == "null"
    );
    assert_eq!(
        call(&invoker, &renamed, "missing-operation", "{}")
            .await
            .unwrap_err()
            .code(),
        "ERR_OPERATION_NOT_FOUND"
    );
    server.join().unwrap();
}

#[tokio::test]
async fn real_http_redirect_and_post_receipt_cancellation_have_one_effect() {
    use std::sync::mpsc;
    for cancel in [false, true] {
        let listener = listener::bind();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (sent, received) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let (head, _) = request(&mut socket);
            assert!(head.starts_with("POST /api/parcels HTTP/1.1"));
            sent.send(()).unwrap();
            if cancel {
                let _ = wait.recv_timeout(std::time::Duration::from_secs(5));
            } else {
                socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: /api/parcels/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                // The redirect turns the POST into a GET without content, so the POST's
                // effect happens once.
                let (mut socket, _) = listener.accept().unwrap();
                let (head, body) = request(&mut socket);
                assert!(head.starts_with("GET /api/parcels/elsewhere HTTP/1.1"));
                assert!(!head.to_ascii_lowercase().contains("content-type:"));
                assert!(body.is_empty());
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"parcelId\":\"box-7\"}").unwrap();
            }
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err());
        });
        let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
        let provider = OpenApi::default().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let client = client.clone();
                async move {
                    dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel)
                        .await
                }
            },
        );
        let interface = document(&origin);
        let invoker = sdk::operations(provider);
        let control = CancellationToken::new();
        let (mut input, mut output) = invoker
            .invoke(
                OperationRequest::operation(interface, "create"),
                control.clone(),
            )
            .unwrap()
            .split();
        input.send(JsonValue::parse("{}").unwrap()).await.unwrap();
        input.close();
        if cancel {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(30), terminal(&mut output))
                    .await
                    .is_err()
            );
            received
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            control.cancel();
            let Some(OutputEvent::Error(error)) = terminal(&mut output).await else {
                panic!("cancellation ends the attempt");
            };
            assert_eq!(error.code(), "ERR_CANCELLED");
        } else {
            let Some(OutputEvent::Output(value)) = terminal(&mut output).await else {
                panic!("the redirected call returns a value");
            };
            assert_eq!(value.text(), r#"{"parcelId":"box-7"}"#);
            assert!(matches!(
                terminal(&mut output).await,
                Some(OutputEvent::Complete)
            ));
        }
        drop(output);
        let _ = release.send(());
        server.join().unwrap();
    }
}

/// The next event other than the provider's input closure.
async fn terminal<F: Future<Output = Result<(), InvocationError>>>(
    output: &mut openbindings_invocation::InvocationOutput<F>,
) -> Option<OutputEvent> {
    loop {
        match output.next().await {
            Some(OutputEvent::InputClosed) => continue,
            other => return other,
        }
    }
}
