//! A JSON request body reaches the client as the selected value's own JSON: a native
//! input's compact JSON, a parsed input's exact token, measured against
//! `limits.body_bytes` before it is exported, and refused one octet past it.
#[path = "support/sdk.rs"]
mod sdk;
use sdk::{Call, TestCall};
#[path = "support/wire.rs"]
mod wire;
use openbindings::JsonValue;
use openbindings_invocation::{
    BindingInvoker, BindingInvokerExt, BindingRequest, CancellationToken, InvocationError,
    OutputEvent,
};
use openbindings_openapi::{KIND_31, OpenApi};
use serde_json_compat::json;
use wire::{Seen, host};

fn request() -> BindingRequest {
    let document = json!({
        "openapi": "3.1.2",
        "info": {"title": "Upload", "version": "1"},
        "servers": [{"url": "https://a.test"}],
        "paths": {"/upload": {"post": {
            "requestBody": {"required": true, "content": {"application/json": {}}},
            "responses": {"204": {"description": "empty"}}
        }}}
    });
    let binding = json!({"path": "/upload", "method": "post"});
    sdk::request(KIND_31, &sdk::source_data(&document, None), &binding, None)
}

fn limited(body_bytes: usize) -> OpenApi {
    let mut options = openbindings_openapi::Options::default();
    options.limits.body_bytes = body_bytes;
    OpenApi::new(options).unwrap()
}

/// Send one input value as it is, native or parsed, then close input.
async fn send<P: BindingInvoker>(provider: &P, input: JsonValue) -> Result<(), InvocationError> {
    let call = provider
        .invoke(request(), CancellationToken::new())
        .expect("admitted request");
    let (mut sender, mut output) = call.split();
    let sending = async move {
        let _ = sender.send(input).await;
        sender.close();
    };
    let receiving = async {
        while let Some(event) = output.next().await {
            match event {
                OutputEvent::Complete => return Ok(()),
                OutputEvent::Error(error) => return Err(error),
                _ => {}
            }
        }
        Err(InvocationError::transport_closed())
    };
    tokio::join!(sending, receiving).1
}

#[tokio::test]
async fn a_native_json_body_is_sent_as_its_own_compact_json() {
    const EXACT: &str = r#"{"a":"x","b":[true,null],"c":{"d":false}}"#;
    let native = || {
        JsonValue::from_native(&json!({"body": {"a": "x", "b": [true, null], "c": {"d": false}}}))
            .expect("a native value")
    };
    let seen = Seen::default();
    let at = limited(EXACT.len()).with_transport(host(seen.clone()));
    send(&at, native()).await.unwrap();
    assert_eq!(seen.borrow()[0].body.as_deref(), Some(EXACT));
    assert_eq!(
        seen.borrow()[0].header("content-type"),
        Some("application/json")
    );
    // One octet short of its compact length refuses before dispatch.
    let past = limited(EXACT.len() - 1).with_transport(host(seen.clone()));
    assert_eq!(
        send(&past, native()).await.unwrap_err().code(),
        "ERR_REFUSED"
    );
    assert_eq!(seen.borrow().len(), 1);
}

#[tokio::test]
async fn a_parsed_json_body_is_sent_as_written_and_held_to_body_bytes() {
    const EXACT: &str = r#"{"n":1.50,"e":1e2,"big":123456789012345678901234567890,"s":"é"}"#;
    let input = format!(r#"{{"body":{EXACT}}}"#);
    let seen = Seen::default();
    let at = limited(EXACT.len()).with_transport(host(seen.clone()));
    send(&at, JsonValue::parse(&input).unwrap()).await.unwrap();
    assert_eq!(seen.borrow()[0].body.as_deref(), Some(EXACT));

    let short = limited(EXACT.len() - 1);
    let decided = short
        .call_result(&request(), Some(&JsonValue::parse(&input).unwrap()))
        .await;
    let Ok(Call::Refused(refusal)) = decided else {
        panic!("one octet past limits.body_bytes refuses: {decided:?}");
    };
    assert_eq!(refusal.code(), "body-unsendable");
    assert_eq!(refusal.remedy().target(), "limits.body_bytes");
    let past = short.with_transport(host(seen.clone()));
    assert_eq!(
        send(&past, JsonValue::parse(&input).unwrap())
            .await
            .unwrap_err()
            .code(),
        "ERR_REFUSED"
    );
    assert_eq!(seen.borrow().len(), 1);
}
