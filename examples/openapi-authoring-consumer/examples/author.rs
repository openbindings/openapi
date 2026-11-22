use std::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};
fn main() {
    // The source embeds the description as a JSON object; JSON text in a string works too.
    let data = r#"{"document":{"openapi":"3.1.2","paths":{"/items":{"get":{"operationId":"listItems"}}}}}"#;
    let result = pin!(openapi_authoring_consumer::check_and_author(
        data,
        "/paths/~1items/get"
    ))
    .poll(&mut Context::from_waker(Waker::noop()));
    match result {
        Poll::Ready(Ok(document)) => println!("{}", document.text()),
        Poll::Ready(Err(e)) => panic!("{e}"),
        Poll::Pending => panic!("use an executor for a suspending provider"),
    }
}
