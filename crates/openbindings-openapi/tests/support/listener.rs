//! Allocate a loopback listener in an optional host-provided port range.
use std::net::{Ipv4Addr, TcpListener};

pub fn bind() -> TcpListener {
    let Ok(range) = std::env::var("OPENAPI_TEST_PORT_RANGE") else {
        return TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    };
    let (first, last) = range
        .split_once('-')
        .expect("expected first-last port range");
    (first.parse::<u16>().unwrap()..=last.parse::<u16>().unwrap())
        .find_map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())
        .expect("no test listener available in the supplied range")
}
