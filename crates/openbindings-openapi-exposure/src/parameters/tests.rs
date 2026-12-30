//! A whole Cookie field, which only an existing binding can map.
use super::*;
use http::Request;

fn slot(at: At, wire: &str) -> Slot {
    Slot {
        at,
        wire: wire.into(),
        member: "it".into(),
        value: Texts::One(Scalar::String),
        codec: Codec::usual(at),
        required: false,
        except: vec![],
    }
}
fn from(slot: Slot, lines: &[&[u8]]) -> Result<Members, Refused> {
    let mut request = Request::builder().uri("/");
    for line in lines {
        request = request.header("Cookie", *line);
    }
    let request = request.body(()).unwrap().into_parts().0;
    read(&[slot], &[], &[], &[], &request, JsonLimits::default())
}
fn it(text: &str) -> Members {
    vec![("it".into(), text.into())]
}

#[test]
fn several_cookie_lines_are_one_field_for_a_cookie_and_for_the_whole_header() {
    let two: [&[u8]; 2] = [b"theme=dark", b"session=abc; last=1"];
    for name in ["Cookie", "cookie"] {
        let whole = r#""theme=dark; session=abc; last=1""#;
        assert_eq!(from(slot(At::Header, name), &two), Ok(it(whole)));
    }
    for (name, text) in [("theme", "dark"), ("session", "abc"), ("last", "1")] {
        let text = format!("\"{text}\"");
        assert_eq!(from(slot(At::Cookie, name), &two), Ok(it(&text)), "{name}");
    }
    assert_eq!(from(slot(At::Header, "Cookie"), &[]), Ok(vec![]));
    let empty: [&[u8]; 1] = [b""];
    assert_eq!(from(slot(At::Header, "Cookie"), &empty), Ok(it("\"\"")));
}

#[test]
fn a_foreign_cookie_may_hold_what_an_own_one_may_not() {
    let lines: [&[u8]; 2] = [b"theme=d\xe9; ; bare; =x", b"session=abc"];
    let own = from(slot(At::Cookie, "session"), &lines);
    assert_eq!(own, Ok(it("\"abc\"")));
    for refused in [slot(At::Cookie, "theme"), slot(At::Header, "Cookie")] {
        let at = refused.at;
        let why = from(refused, &lines).unwrap_err();
        assert_eq!(why.at, at);
        assert!(why.message.ends_with("is not plain text"), "{why}");
    }
}
