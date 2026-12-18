//! Native carriage against the native-value SDK (`from_native`, `construct_native`,
//! `view().native_octets()`); it does not compile against an SDK without them. The
//! transport records each request and echoes its body and `Content-Type` as a 200. Outputs
//! are kept as emitted: binary is read as native octets and typed bytes before its Base64.
#[path = "support/sdk.rs"]
mod sdk;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use dynamic_openapi_client::{
    Cancellation, Header, Outcome,
    transport::{
        BodyState, HeaderDelivery, HostCapabilities, PreparedRequest, Provenance, ResponseInput,
        TransportResult, UploadState,
    },
};
use openbindings::JsonValue;
use openbindings_invocation::{BindingInvokerExt, CancellationToken, InvocationError, OutputEvent};
use openbindings_openapi::{KIND_30, KIND_31, KIND_32, OpenApi, OpenApiDiagnostic};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json_compat::json;
use std::{cell::RefCell, collections::BTreeMap, fmt, pin::Pin, rc::Rc, sync::Arc};

const KINDS: [(&str, &str); 3] = [(KIND_32, "3.2.0"), (KIND_31, "3.1.2"), (KIND_30, "3.0.4")];
const ORIGIN: &str = "https://echo.example.test";
const MIB: usize = 1 << 20;

/// Native binary: written with `serialize_bytes`, read back with `deserialize_bytes`.
struct NativeBytes(Vec<u8>);
impl Serialize for NativeBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}
impl<'de> Deserialize<'de> for NativeBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Octets;
        impl de::Visitor<'_> for Octets {
            type Value = NativeBytes;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("native octets")
            }
            fn visit_bytes<E: de::Error>(self, octets: &[u8]) -> Result<NativeBytes, E> {
                Ok(NativeBytes(octets.to_vec()))
            }
        }
        deserializer.deserialize_bytes(Octets)
    }
}

/// One POST target per media type, each echoing its own media.
fn source(kind: &'static str, version: &str) -> (&'static str, String) {
    let echo = |media: &str| {
        json!({"post": {
            "requestBody": {"required": true, "content": {media: {}}},
            "responses": {"200": {"description": "echo", "content": {media: {}}}}
        }})
    };
    let document = json!({
        "openapi": version,
        "info": {"title": "Native carriage", "version": "1"},
        "servers": [{"url": ORIGIN}],
        "paths": {"/bin": echo("application/octet-stream"), "/json": echo("application/json")}
    });
    (kind, sdk::source_data(&document, None))
}

/// What reached the wire for one request: every `Content-Type` value and the body octets.
struct Wire {
    method: String,
    target: String,
    media: Vec<Vec<u8>>,
    body: Option<Vec<u8>>,
}
type Seen = Rc<RefCell<Vec<Wire>>>;

/// Record each request, then answer 200 with its body and `Content-Type`.
fn echo(
    seen: Seen,
) -> impl Fn(PreparedRequest, Cancellation) -> Pin<Box<dyn Future<Output = Outcome>>> {
    move |request, cancellation| {
        let seen = seen.clone();
        Box::pin(async move {
            request
                .invoke(
                    cancellation,
                    &HostCapabilities::programmable(),
                    move |wire, _| async move {
                        let recorded = Wire {
                            method: wire.method().as_str().to_owned(),
                            target: wire.target().to_owned(),
                            media: wire
                                .headers()
                                .iter()
                                .filter(|h| h.name().eq_ignore_ascii_case("content-type"))
                                .map(|h| h.value().to_vec())
                                .collect(),
                            body: wire.body().map(|b| b.to_vec()),
                        };
                        let media = recorded.media.first().cloned().unwrap_or_default();
                        let body = recorded.body.clone().unwrap_or_default();
                        seen.borrow_mut().push(recorded);
                        let mut response = ResponseInput::new(
                            200,
                            vec![Header::new("content-type", media.as_slice())],
                            Arc::from(body.as_slice()),
                            BodyState::Complete,
                            Provenance::Wire,
                        );
                        response.header_delivery = HeaderDelivery::Complete;
                        TransportResult {
                            upload: UploadState::Complete,
                            response: Some(response),
                            error_detail: None,
                        }
                    },
                )
                .await
        })
    }
}

/// One call's requests, and its values as emitted or its error code.
struct Exchange {
    wires: Vec<Wire>,
    values: Result<Vec<JsonValue>, String>,
}

/// Invoke `POST path` on a fresh echo provider, sending `input` itself, then closing input.
async fn exchange(src: &(&str, String), path: &str, input: JsonValue) -> Exchange {
    exchange_mapped(src, path, None, input).await
}

/// [`exchange`] under an output map of `(body member, header field, header member)`.
async fn exchange_mapped(
    src: &(&str, String),
    path: &str,
    output: Option<(&str, &str, &str)>,
    input: JsonValue,
) -> Exchange {
    let seen = Seen::default();
    let provider = OpenApi::default().with_transport(echo(seen.clone()));
    let binding = match output {
        None => json!({"path": path, "method": "post"}),
        Some((body, field, member)) => json!({
            "path": path,
            "method": "post",
            "output": {"body": body, "header": {field: member}}
        }),
    };
    let request = sdk::request(src.0, &src.1, &binding, None);
    let call = provider
        .invoke(request, CancellationToken::new())
        .expect("admitted request");
    let control = call.control();
    let (mut sender, mut output) = call.split();
    let sending = async move {
        let _ = sender.send(input).await;
        sender.close();
    };
    let receiving = async {
        let mut values = vec![];
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Output(value) => values.push(value),
                OutputEvent::Complete => return Ok(values),
                OutputEvent::Error(error) => {
                    assert!(values.is_empty(), "an error precedes every value");
                    return Err(error);
                }
                _ => {}
            }
        }
        Err(InvocationError::transport_closed())
    };
    let values = tokio::join!(sending, receiving).1;
    let why = control.diagnostic();
    let why = why
        .as_ref()
        .and_then(|why| why.downcast_ref::<OpenApiDiagnostic>());
    why.into_iter().for_each(sdk::check_reason);
    let values = values.map_err(|e| e.code().to_owned());
    Exchange {
        wires: seen.take(),
        values,
    }
}

/// Exactly one request, `POST` to `path` with `media` and exactly `body`.
fn check_wire(run: &Exchange, path: &str, media: &str, body: &[u8]) {
    assert_eq!(run.wires.len(), 1, "exactly one request, no duplicate");
    let wire = &run.wires[0];
    assert_eq!(wire.method, "POST");
    assert_eq!(wire.target, format!("{ORIGIN}{path}"));
    assert!(
        wire.media == [media.as_bytes()],
        "exactly one Content-Type, {media}"
    );
    assert!(wire.body.as_deref() == Some(body), "exact request body");
}

/// `n` octets including 0x00, 0xFF and sequences that are not UTF-8.
fn octets(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| match i {
            0 => 0x00,
            1 => 0xFF,
            _ => (i as u8).wrapping_mul(167) ^ (i >> 8) as u8,
        })
        .collect()
}

/// `{"body": bytes}` built natively, its body held as native octets.
fn native_input(bytes: &[u8]) -> JsonValue {
    let input =
        JsonValue::from_native(&BTreeMap::from([("body", NativeBytes(bytes.to_vec()))])).unwrap();
    let view = input.view();
    let body = view.get("body").expect("a body member");
    assert!(
        body.native_octets() == Some(bytes),
        "the input body is native"
    );
    input
}

/// The octet-stream echo: raw octets on the wire, one value holding them natively, typed
/// back to the same bytes; only then its canonical Base64 string and text.
fn check_binary(run: &Exchange, bytes: &[u8]) {
    check_wire(run, "/bin", "application/octet-stream", bytes);
    let values = run.values.as_ref().expect("a successful terminal");
    assert_eq!(values.len(), 1, "exactly one value, no duplicate");
    let value = &values[0];
    assert!(
        value.view().native_octets() == Some(bytes),
        "native octets kept"
    );
    let typed: NativeBytes = value.construct_native().unwrap();
    assert!(typed.0 == bytes, "typed bytes equal the bytes sent");
    let encoded = B64.encode(bytes);
    assert!(
        value.view().as_str().as_deref() == Some(encoded.as_str()),
        "canonical Base64"
    );
    assert!(
        value.text() == format!("\"{encoded}\""),
        "text is the Base64 string"
    );
}

/// The mapped octet-stream output: its `file` member as native bytes, `media` as text.
struct Mapped {
    file: NativeBytes,
    media: String,
}
impl<'de> Deserialize<'de> for Mapped {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> de::Visitor<'de> for Members {
            type Value = Mapped;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the file and media members")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Mapped, A::Error> {
                let (mut file, mut media) = (None, None);
                while let Some(name) = map.next_key::<String>()? {
                    match name.as_str() {
                        "file" if file.is_none() => file = Some(map.next_value()?),
                        "media" if media.is_none() => media = Some(map.next_value()?),
                        _ => return Err(de::Error::custom(format!("unexpected member {name}"))),
                    }
                }
                Ok(Mapped {
                    file: file.ok_or_else(|| de::Error::missing_field("file"))?,
                    media: media.ok_or_else(|| de::Error::missing_field("media"))?,
                })
            }
        }
        deserializer.deserialize_map(Members)
    }
}

/// The octet-stream echo under `{"body":"file","header":{"content-type":"media"}}`: one
/// object whose `file` member holds the octets natively and types back to them, beside the
/// echoed `Content-Type`; only then its Base64 and text.
fn check_mapped(run: &Exchange, bytes: &[u8]) {
    check_wire(run, "/bin", "application/octet-stream", bytes);
    let values = run.values.as_ref().expect("a successful terminal");
    assert_eq!(values.len(), 1, "exactly one value, no duplicate");
    let value = &values[0];
    let view = value.view();
    let file = view.get("file").expect("a file member");
    assert!(
        file.native_octets() == Some(bytes),
        "native octets kept through the output map"
    );
    let typed: Mapped = value.construct_native().unwrap();
    assert!(typed.file.0 == bytes, "typed bytes equal the bytes sent");
    assert_eq!(typed.media, "application/octet-stream", "mapped header");
    let encoded = B64.encode(bytes);
    assert!(
        file.as_str().as_deref() == Some(encoded.as_str()),
        "canonical Base64"
    );
    assert!(
        value.text() == format!(r#"{{"file":"{encoded}","media":"application/octet-stream"}}"#),
        "body member, then the header member"
    );
}

#[tokio::test]
async fn an_output_map_keeps_native_octets_beside_mapped_headers() {
    let output = Some(("file", "content-type", "media"));
    for size in [0, 32, MIB] {
        let bytes = octets(size);
        let text = JsonValue::parse(format!(r#"{{"body":"{}"}}"#, B64.encode(&bytes)).as_str())
            .unwrap_or_else(|why| panic!("{size} B text input refused: {why:?}"));
        let inputs = [("native", native_input(&bytes)), ("text", text)];
        for (kind, version) in KINDS {
            let src = source(kind, version);
            for (label, input) in &inputs {
                let run = exchange_mapped(&src, "/bin", output, input.clone()).await;
                if let Err(code) = &run.values {
                    panic!("{version} {label} {size} B: {code}");
                }
                check_mapped(&run, &bytes);
            }
        }
    }
}

#[tokio::test]
async fn an_octet_stream_echo_keeps_native_octets() {
    for size in [32, 1 << 16, MIB] {
        let bytes = octets(size);
        let text = JsonValue::parse(format!(r#"{{"body":"{}"}}"#, B64.encode(&bytes)).as_str())
            .unwrap_or_else(|why| panic!("{size} B text input refused: {why:?}"));
        let inputs = [("native", native_input(&bytes)), ("text", text)];
        for (kind, version) in KINDS {
            let src = source(kind, version);
            for (label, input) in &inputs {
                let run = exchange(&src, "/bin", input.clone()).await;
                if let Err(code) = &run.values {
                    panic!("{version} {label} {size} B: {code}");
                }
                check_binary(&run, &bytes);
            }
        }
    }
}

#[tokio::test]
async fn a_json_echo_keeps_exact_large_integers() {
    let native = BTreeMap::from([
        ("id".to_owned(), 9_007_199_254_740_993u64),
        ("max".to_owned(), u64::MAX),
    ]);
    let body = r#"{"id":9007199254740993,"max":18446744073709551615}"#;
    let inputs = [
        JsonValue::from_native(&BTreeMap::from([("body", &native)])).unwrap(),
        JsonValue::parse(format!(r#"{{"body":{body}}}"#).as_str()).unwrap(),
    ];
    for (kind, version) in KINDS {
        let src = source(kind, version);
        for input in &inputs {
            let run = exchange(&src, "/json", input.clone()).await;
            check_wire(&run, "/json", "application/json", body.as_bytes());
            let values = run.values.as_ref().expect("a successful terminal");
            assert_eq!(
                values.len(),
                1,
                "{version}: exactly one value, no duplicate"
            );
            let typed: BTreeMap<String, u64> = values[0].construct_native().unwrap();
            assert_eq!(typed, native, "{version}: exact integers");
            assert_eq!(values[0].text(), body, "{version}: exact text");
        }
    }
}
