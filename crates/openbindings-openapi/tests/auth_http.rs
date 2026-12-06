//! Real loopback wire evidence with manufactured credentials and a no-follow host: the
//! adapter follows redirects itself, keeping the credential on its origin only. A 401 to
//! the first request asks for that origin's credentials again; a 403 is a status no
//! `failure` maps.
#[path = "support/sdk.rs"]
mod sdk;
use dynamic_openapi_client::{Cancellation, transport::PreparedRequest};
use openbindings_openapi::{DirectLoopback, OpenApi};
use std::io::{Read, Write};
use std::net::TcpListener;

/// Read one request head and return it with its `Authorization` field values.
fn request(listener: &TcpListener) -> (std::net::TcpStream, String, Vec<String>) {
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut buf = vec![];
    loop {
        let mut b = [0];
        socket.read_exact(&mut b).unwrap();
        buf.push(b[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
        assert!(buf.len() < 65536);
    }
    let head = String::from_utf8(buf).unwrap();
    let auth = head
        .lines()
        .filter(|l| l.to_lowercase().starts_with("authorization:"))
        .map(|l| l.split_once(':').unwrap().1.trim().to_owned())
        .collect();
    (socket, head, auth)
}

#[tokio::test]
async fn authenticated_wire_and_status_effects() {
    for (kind, text) in [
        (
            openbindings_openapi::KIND_31,
            include_str!("fixtures/auth/service-3.1.2.json"),
        ),
        (
            openbindings_openapi::KIND_30,
            include_str!("fixtures/auth/service-3.0.4.json"),
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        // Another port is another origin.
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let elsewhere = format!("http://{}/elsewhere", other.local_addr().unwrap());
        let body = r#"{"n":9007199254740993}"#;
        let server = std::thread::spawn(move || {
            let bearer = vec!["Bearer wire-fixture-token".to_owned()];
            for status in [200, 401, 403, 302] {
                let (mut socket, head, auth) = request(&listener);
                assert!(head.starts_with("GET /items HTTP/1.1\r\n"));
                assert_eq!(auth, bearer);
                write!(socket,"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nLocation: /moved\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
            // The same origin keeps the credential; another origin never receives it.
            let (mut socket, head, auth) = request(&listener);
            assert!(head.starts_with("GET /moved HTTP/1.1\r\n"));
            assert_eq!(auth, bearer);
            write!(socket,"HTTP/1.1 307 Fixture\r\nLocation: {elsewhere}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            let (mut socket, head, auth) = request(&other);
            assert!(head.starts_with("GET /elsewhere HTTP/1.1\r\n"));
            assert!(auth.is_empty());
            write!(socket,"HTTP/1.1 200 Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            6
        });
        let data = serde_json_compat::json!({"document": text.replace("https://api.example.test", &origin)}).to_string();
        let context = serde_json_compat::json!({"credentials":{&origin:{"ServiceToken":"wire-fixture-token"}}});
        let client = dynamic_openapi_client_reqwest::Client::new().unwrap();
        let mut options = openbindings_openapi::Options::default();
        options.direct_loopback = DirectLoopback::Origins([origin.clone()].into());
        let p = OpenApi::new(options).unwrap().with_transport(
            move |request: PreparedRequest, cancel: Cancellation| {
                let client = client.clone();
                async move {
                    dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancel)
                        .await
                }
            },
        );
        let target = serde_json_compat::json!({"path": "/items", "method": "get"});
        for status in [200, 401, 403, 302] {
            let request = sdk::request(kind, &data, &target, Some(&context));
            let (values, outcome) = sdk::drive(&p, request, &["{}"]).await;
            if status == 401 {
                // The credentials were rejected: the destination's are asked for again, and
                // nothing from the response, the status line or the body, is carried.
                assert!(values.is_empty());
                let error = outcome.unwrap_err();
                let challenge = sdk::challenge(&error);
                assert_eq!(
                    sdk::credential_origin(&challenge["schema"]).as_deref(),
                    Some(origin.as_str())
                );
                let text = challenge.to_string();
                assert!(!text.contains("Fixture") && !text.contains("9007199254740993"));
                assert!(!text.contains("wire-fixture-token"));
            } else if status == 403 {
                // No `failure` maps a non-2xx: it fails with the kind's code and no data.
                assert!(values.is_empty());
                let error = outcome.unwrap_err();
                assert_eq!(error.code(), openbindings_openapi::CODE_STATUS);
                assert!(error.data().is_none());
            } else {
                // The 302 is followed, through a 307 to another origin, to a 200.
                assert_eq!(values, [body]);
                outcome.unwrap();
            }
        }
        assert_eq!(server.join().unwrap(), 6);
    }
}

#[test]
fn the_hosts_token_request_goes_to_the_elected_server() {
    use serde_json_compat::json;
    const LOCATION: &str = "https://docs.example.test/spec/openapi.json";
    for (kind, version) in [
        (openbindings_openapi::KIND_30, "3.0.4"),
        (openbindings_openapi::KIND_31, "3.1.2"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let server = format!("{origin}/api/");
        let doc = json!({
            "openapi":version,"info":{"title":"Relative flow URLs","version":"1"},"servers":[{"url":server}],
            "components":{"securitySchemes":{"OAuth":{"type":"oauth2","flows":{"authorizationCode":{
                "authorizationUrl":"authorize","tokenUrl":"token","scopes":{}}}}}},
            "paths":{"/items":{"get":{"security":[{"OAuth":[]}],"responses":{"204":{"description":"empty"}}}}}
        });
        let mut options = openbindings_openapi::Options::default();
        options.direct_loopback = DirectLoopback::Origins([origin.clone()].into());
        options
            .location_documents
            .insert(LOCATION.into(), doc.to_string().into_bytes().into());
        let provider = OpenApi::new(options).unwrap();
        let call = sdk::request(
            kind,
            &json!({"location": LOCATION}).to_string(),
            &json!({"path":"/items","method":"get"}),
            Some(&json!({"server":{"url": server}})),
        );
        let openbindings_openapi::Preflight::Challenge(prompt) = provider
            .preflight_details(&call, &openbindings_invocation::CancellationToken::new())
            .unwrap()
        else {
            panic!("expected a credential challenge");
        };
        let challenge: serde_json_compat::Value =
            serde_json_compat::from_str(prompt.value().value().text()).unwrap();
        let facts = &challenge["schema"]["properties"]["credentials"]["properties"][&origin]["properties"]
            ["OAuth"]["oauth2"];
        assert_eq!(facts["authorizationUrl"], format!("{server}authorize"));
        let token = url::Url::parse(facts["tokenUrl"].as_str().unwrap()).unwrap();
        assert_eq!(token.origin().ascii_serialization(), origin);
        // Token acquisition belongs to the host. Follow the advertised endpoint for
        // its POST and inspect what arrived at the API server's loopback listener.
        let mut host =
            std::net::TcpStream::connect((token.host_str().unwrap(), token.port().unwrap()))
                .unwrap();
        write!(
            host,
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\n\r\n",
            token.path(),
            token.authority()
        )
        .unwrap();
        let (_connection, head, _) = request(&listener);
        assert!(head.starts_with(&format!("POST /api/token HTTP/1.1\r\nHost: {address}\r\n")));
    }
}
