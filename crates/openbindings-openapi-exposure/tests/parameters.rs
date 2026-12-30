//! Members in the path, the query, the header and cookies, in every style of OpenAPI. The
//! adapter that callers use writes each request, and the texts expected here are those of
//! OpenAPI's own table of styles (3.1.2 section 4.8.12.6, 3.2.1 section 4.12.6).
mod support;
use http::{Method, StatusCode, request::Parts};
use openbindings::JsonLimits;
use openbindings_openapi::{KIND_31, KIND_32};
use openbindings_openapi_exposure::{
    At, Edition, Exposures, Found, Limit, Loss, Mounts, Place, Refused, Representation, Style,
};
use serde_json::{Value, json};
use support::*;

const BOTH: &[Edition] = &[Edition::V31, Edition::V32];
const NEW: &[Edition] = &[Edition::V32];
const OLD: &[Edition] = &[Edition::V31];

fn text() -> Value {
    json!({"type": "string"})
}
fn whole() -> Value {
    json!({"type": "integer"})
}
fn list(items: Value) -> Value {
    json!({"type": "array", "items": items, "minItems": 1})
}
fn number() -> Value {
    json!({"type": "number"})
}
/// The object of OpenAPI's table.
fn color() -> Value {
    object(
        json!({"R": whole(), "G": whole(), "B": whole()}),
        &["R", "G", "B"],
    )
}
fn words() -> Value {
    object(json!({"k": text(), "z": text()}), &["k"])
}
fn at(path: &str) -> Place {
    Place::at("GET", path)
}
fn path(style: Style) -> Place {
    at("/x/{a}").path_as("a", style)
}
fn query(style: Style) -> Place {
    at("/x").query_as("a", "a", style)
}
fn header(style: Style) -> Place {
    at("/x").header_as("A", "a", style)
}
fn cookie(style: Style) -> Place {
    at("/x").cookie_as("a", "a", style)
}
fn made(members: Value, required: &[&str], place: Place) -> Result<Exposures, String> {
    let document = document(json!({"one": {"input": object(members, required)}}));
    let made = set(&document, vec![("one", place)]);
    made.map_err(|why| reasons::<()>(Err(why)))
}
/// One operation whose input needs the member `a`.
fn one(schema: Value, place: Place) -> Exposures {
    made(json!({"a": schema}), &["a"], place).unwrap()
}
fn wrong(schema: Value, place: Place) -> String {
    made(json!({"a": schema}), &["a"], place).unwrap_err()
}
#[track_caller]
fn says(text: &str, words: &str) {
    assert!(text.contains(words), "wanted {words:?}, got:\n{text}");
}

/// What the adapter sends for this input, and what arrives, or the adapter's refusal.
async fn sends(
    exposures: &Exposures,
    edition: Edition,
    input: &str,
) -> Result<(Parts, String), String> {
    let described = exposures.describe_for(&address(), edition).unwrap();
    let host = Host::new(exposures, Gives::One(None));
    let seen = call(&host, &described, "one", Some(input)).await;
    let Some(head) = host.heads.lock().unwrap().pop() else {
        return Err(seen.error.unwrap());
    };
    let reached = host.reached.lock().unwrap().pop();
    let (_, arrived) = reached.unwrap_or_else(|| panic!("not read: {head:?}, {seen:?}"));
    let arrived = arrived.unwrap().text().into_owned();
    // The description can be mounted, and then says the same.
    let paths = described.openapi["paths"].to_string();
    let mounted = Mounts::new(&described.document, ["one.http"]);
    let mounted = mounted.unwrap_or_else(|why| panic!("{why:?}\n{paths}"));
    let path = head.uri.path().strip_prefix(MOUNT).unwrap();
    let target = mounted.find(&Method::GET, path).one().expect("mounted");
    let read = target.decode(&head, path, b"", JsonLimits::default());
    assert_eq!(read.unwrap().unwrap().text(), arrived, "{paths}");
    Ok((head, arrived))
}
/// The target below the mount for an empty name, and else the field of that name.
fn wire(head: &Parts, field: &str) -> String {
    let uri = head.uri.path_and_query().unwrap().as_str();
    match field {
        "" => uri.strip_prefix(MOUNT).unwrap().to_owned(),
        name => head.headers[name].to_str().unwrap().to_owned(),
    }
}
/// What a request that somebody else wrote says.
fn reads(exposures: &Exposures, target: &str, fields: &[(&str, &str)]) -> Result<String, Refused> {
    let mut request = http::Request::builder().uri(format!("{MOUNT}{target}"));
    for (name, value) in fields {
        request = request.header(*name, *value);
    }
    let head = request.body(()).unwrap().into_parts().0;
    let path = head.uri.path().strip_prefix(MOUNT).unwrap().to_owned();
    let one = exposures.get("one").unwrap();
    let read = one.decode(&head, &path, b"", JsonLimits::default())?;
    Ok(read.expect("an input").text().into_owned())
}

#[tokio::test]
async fn each_style_is_written_as_openapi_shows_it_and_read_back() {
    let string = r#""blue""#;
    let array = r#"["blue","black","brown"]"#;
    let map = r#"{"B":150,"G":200,"R":100}"#;
    let (form, joined) = (Style::form(), Style::form().exploded(false));
    let (simple, simply) = (Style::simple(), Style::simple().exploded(true));
    let (label, labels) = (Style::label(), Style::label().exploded(true));
    let (matrix, matrices) = (Style::matrix(), Style::matrix().exploded(true));
    let (space, pipe) = (Style::space_delimited(), Style::pipe_delimited());
    let (deep, raw) = (Style::deep_object(), Style::cookie());
    let json = "%7B%22B%22%3A150%2C%22G%22%3A200%2C%22R%22%3A100%7D";
    let (json_path, json_query) = (format!("/x/{json}"), format!("/x?a={json}"));
    let json_whole = format!("/x?{json}");
    let whole = |as_| at("/x").querystring("a", as_);
    #[rustfmt::skip]
    let rows = [
        (BOTH, path(simple), "", string, "/x/blue"),
        (BOTH, path(simple), "", array, "/x/blue,black,brown"),
        (BOTH, path(simply), "", array, "/x/blue,black,brown"),
        (BOTH, path(simple), "", map, "/x/B,150,G,200,R,100"),
        (BOTH, path(simply), "", map, "/x/B=150,G=200,R=100"),
        (BOTH, path(label), "", string, "/x/.blue"),
        (BOTH, path(labels), "", string, "/x/.blue"),
        (BOTH, path(label), "", array, "/x/.blue,black,brown"),
        (BOTH, path(labels), "", array, "/x/.blue.black.brown"),
        (BOTH, path(label), "", map, "/x/.B,150,G,200,R,100"),
        (BOTH, path(labels), "", map, "/x/.B=150.G=200.R=100"),
        (BOTH, path(matrix), "", string, "/x/;a=blue"),
        (BOTH, path(matrices), "", string, "/x/;a=blue"),
        (BOTH, path(matrix), "", array, "/x/;a=blue,black,brown"),
        (BOTH, path(matrices), "", array, "/x/;a=blue;a=black;a=brown"),
        (BOTH, path(matrix), "", map, "/x/;a=B,150,G,200,R,100"),
        (BOTH, path(matrices), "", map, "/x/;B=150;G=200;R=100"),
        (BOTH, path(Style::json()), "", map, &json_path),
        (BOTH, path(Style::text()), "", string, "/x/blue"),
        (BOTH, query(form), "", string, "/x?a=blue"),
        (BOTH, query(joined), "", string, "/x?a=blue"),
        (BOTH, query(joined), "", array, "/x?a=blue,black,brown"),
        (BOTH, query(form), "", array, "/x?a=blue&a=black&a=brown"),
        (BOTH, query(joined), "", map, "/x?a=B,150,G,200,R,100"),
        (BOTH, query(form), "", map, "/x?B=150&G=200&R=100"),
        (BOTH, query(space), "", array, "/x?a=blue%20black%20brown"),
        (BOTH, query(space), "", map, "/x?a=B%20150%20G%20200%20R%20100"),
        (BOTH, query(pipe), "", array, "/x?a=blue%7Cblack%7Cbrown"),
        (BOTH, query(pipe), "", map, "/x?a=B%7C150%7CG%7C200%7CR%7C100"),
        (BOTH, query(deep), "", map, "/x?a%5BB%5D=150&a%5BG%5D=200&a%5BR%5D=100"),
        (BOTH, query(Style::json()), "", map, &json_query),
        (BOTH, query(Style::text()), "", string, "/x?a=blue"),
        (BOTH, header(simple), "a", string, "blue"),
        (BOTH, header(simple), "a", array, "blue,black,brown"),
        (BOTH, header(simple), "a", map, "B,150,G,200,R,100"),
        (BOTH, header(simply), "a", map, "B=150,G=200,R=100"),
        (BOTH, header(Style::json()), "a", map, map),
        (BOTH, header(Style::text()), "a", string, "blue"),
        (BOTH, cookie(form), "cookie", string, "a=blue"),
        (OLD, cookie(joined), "cookie", string, "a=blue"),
        (BOTH, cookie(form), "cookie", r#"["blue"]"#, "a=blue"),
        (OLD, cookie(joined), "cookie", r#"["blue"]"#, "a=blue"),
        (NEW, cookie(raw), "cookie", string, "a=blue"),
        (NEW, cookie(raw), "cookie", array, "a=blue; a=black; a=brown"),
        (NEW, cookie(raw), "cookie", map, "B=150; G=200; R=100"),
        (BOTH, cookie(Style::text()), "cookie", string, "a=blue"),
        (BOTH, cookie(Style::json()), "cookie", "true", "a=true"),
        (NEW, whole(Representation::Json), "", map, &json_whole),
        (NEW, whole(Representation::Text), "", r#""a b+c=d&é""#, "/x?a%20b%2Bc%3Dd%26%C3%A9"),
    ];
    for (editions, place, field, value, expected) in rows {
        let schema = match value.as_bytes()[0] {
            b'"' => text(),
            b'[' => list(text()),
            b't' => json!({"type": "boolean"}),
            _ => color(),
        };
        let exposures = one(schema, place);
        let input = format!(r#"{{"a":{value}}}"#);
        for edition in editions {
            let (head, arrived) = sends(&exposures, *edition, &input).await.unwrap();
            assert_eq!(wire(&head, field), expected, "{edition:?}");
            assert_eq!(arrived, input, "{edition:?} {expected}");
        }
    }
}

/// What a list or an object cannot hold in some style.
type Never = &'static [&'static str];

/// Delimiters, signs with a meaning of their own, and empty texts inside the data.
#[tokio::test]
async fn data_that_looks_like_a_delimiter_arrives_as_it_was_or_is_never_sent() {
    let texts = [
        "a,b", "c d", "50%", "%2C", "é", "&=#?", "+", ";/", ".", "a|b", "'\"\\", "(x)", "x",
    ];
    // What a list and then an object cannot hold at all (OA31-067, OA31-068, OA31-071).
    const HEADER: Never = &["a,b", "&=#?", "é"];
    let rows: Vec<(Place, Option<Never>, Never)> = vec![
        (query(Style::form()), Some(&[]), &[]),
        (query(Style::form().exploded(false)), Some(&[]), &[]),
        (query(Style::json()), Some(&[]), &[]),
        (query(Style::space_delimited()), Some(&["c d"]), &["c d"]),
        (query(Style::pipe_delimited()), Some(&["a|b"]), &["a|b"]),
        (query(Style::deep_object()), None, &[]),
        (path(Style::simple()), Some(&[]), &[]),
        (path(Style::simple().exploded(true)), Some(&[]), &[]),
        (path(Style::json()), Some(&[]), &[]),
        (path(Style::label()), Some(&[]), &[]),
        (path(Style::label().exploded(true)), Some(&["."]), &["."]),
        (path(Style::matrix()), Some(&[]), &[]),
        (path(Style::matrix().exploded(true)), Some(&[]), &[]),
        (header(Style::json()), Some(&["é"]), &["é"]),
        (header(Style::simple()), Some(HEADER), HEADER),
        (header(Style::simple().exploded(true)), Some(HEADER), HEADER),
    ];
    for (place, of_list, of_object) in rows {
        for data in texts {
            let quoted = json!(data);
            let map = format!(r#"{{"k":{quoted},"z":""}}"#);
            let items = format!(r#"["b",{quoted},"","d"]"#);
            let object = Some((words(), map, of_object));
            let list = of_list.map(|never| (list(text()), items, never));
            for (schema, value, never) in object.into_iter().chain(list) {
                let input = format!(r#"{{"a":{value}}}"#);
                let exposures = one(schema, place.clone());
                for edition in BOTH {
                    let sent = sends(&exposures, *edition, &input).await;
                    if never.contains(&data) {
                        assert!(sent.is_err(), "{input} {sent:?}");
                        continue;
                    }
                    let (head, arrived) =
                        sent.unwrap_or_else(|why| panic!("{input} {why} {place:?}"));
                    assert_eq!(arrived, input, "{}", head.uri);
                }
            }
        }
    }
}

#[tokio::test]
async fn numbers_and_booleans_keep_their_type_and_every_digit() {
    let members =
        json!({"n": {"type": "number"}, "i": whole(), "b": {"type": "boolean"}, "s": text()});
    let schema = object(members, &["n", "i", "b", "s"]);
    let input = r#"{"a":{"b":true,"i":9007199254740993,"n":-0.10000000000000000001,"s":"1"}}"#;
    for style in [
        Style::form(),
        Style::form().exploded(false),
        Style::deep_object(),
        Style::json(),
    ] {
        let exposures = one(schema.clone(), query(style));
        for edition in BOTH {
            let (_, arrived) = sends(&exposures, *edition, input).await.unwrap();
            assert_eq!(arrived, input);
        }
    }
    let exposures = one(schema, query(Style::deep_object()));
    for pair in ["a[b]=TRUE", "a[i]=1.0x", "a[n]=", "a[i]=0x1", "a[n]=%201"] {
        let why = reads(&exposures, &format!("/x?{pair}"), &[]).unwrap_err();
        says(
            &why.message,
            "a in the query has a member that is not of its type",
        );
    }
}

#[tokio::test]
async fn reserved_characters_stand_unencoded_and_a_written_escape_is_a_named_loss() {
    let form = Style::form().reserved();
    let why = wrong(text(), query(form));
    says(&why, "a percent sign with two hex digits in a arrives");
    says(&why, "Accept Loss::Escapes");
    one(whole(), query(form)); // No digits can be an escape.

    let exposures = one(text(), query(form).accept(Loss::Escapes));
    assert!(exposures.notes()[0].contains("accepted, a percent sign"));
    for edition in BOTH {
        let host = Host::new(&exposures, Gives::One(None));
        let described = exposures.describe_for(&address(), *edition).unwrap();
        let parameter = &described.openapi["paths"]["/x"]["get"]["parameters"][0];
        assert_eq!(parameter["allowReserved"], true);
        let input = r#"{"a":"a/b:c?d,e %2F+&=#"}"#;
        call(&host, &described, "one", Some(input)).await;
        let sent = host.sent.lock().unwrap().pop().unwrap();
        assert_eq!(sent, "/shop/x?a=a/b:c?d,e%20%2F%2B%26%3D%23");
        let (_, arrived) = host.reached.lock().unwrap().pop().unwrap();
        assert_eq!(arrived.unwrap().text(), r#"{"a":"a/b:c?d,e /+&=#"}"#);
    }
    // An unencoded comma ends an item, so the adapter does not send one inside an item.
    let joined = query(form.exploded(false)).accept(Loss::Escapes);
    let exposures = one(list(text()), joined);
    let notes = exposures.notes().join("\n");
    says(&notes, "cannot send a with a comma inside a piece of it");
    for edition in BOTH {
        let described = exposures.describe_for(&address(), *edition).unwrap();
        let host = Host::new(&exposures, Gives::One(None));
        call(&host, &described, "one", Some(r#"{"a":["b,c"]}"#)).await;
        assert!(host.sent.lock().unwrap().is_empty());
    }

    // OpenAPI 3.2 has it in the path and in cookies too.
    for (place, field, value, expected, arrived) in [
        (
            path(Style::simple().reserved()),
            "",
            "b:c@d/e%2C",
            "/x/b:c@d%2Fe%2C",
            "b:c@d/e,",
        ),
        (
            cookie(form),
            "cookie",
            "b/c=d&e%3B",
            "a=b/c=d&e%3B",
            "b/c=d&e;",
        ),
    ] {
        let exposures = one(text(), place.accept(Loss::Escapes));
        let old = reasons(exposures.describe_for(&address(), Edition::V31));
        says(
            &old,
            "OpenAPI 3.1 has allowReserved in the query only (a limit of OpenAPI)",
        );
        let input = json!({"a": value}).to_string();
        let host = Host::new(&exposures, Gives::One(None));
        let described = exposures.describe_for(&address(), Edition::V32).unwrap();
        call(&host, &described, "one", Some(&input)).await;
        let head = host.heads.lock().unwrap().pop().unwrap();
        assert_eq!(wire(&head, field), expected);
        let (_, reached) = host.reached.lock().unwrap().pop().unwrap();
        let arrived = json!({"a": arrived}).to_string();
        assert_eq!(reached.unwrap().text(), arrived);
    }
    // Such an escape does not end an item, beside fixed text either.
    let style = Style::label().exploded(true).reserved();
    let place = at("/x/{a}!z").path_as("a", style).accept(Loss::Escapes);
    let exposures = one(list(text()), place);
    let described = exposures.describe_for(&address(), Edition::V32).unwrap();
    let host = Host::new(&exposures, Gives::One(None));
    call(&host, &described, "one", Some(r#"{"a":["b%2Ec","d"]}"#)).await;
    assert_eq!(*host.sent.lock().unwrap(), ["/shop/x/.b%2Ec.d!z"]);
    let (_, arrived) = host.reached.lock().unwrap().pop().unwrap();
    assert_eq!(arrived.unwrap().text(), r#"{"a":["b.c","d"]}"#);
    // Octets that are no UTF-8 have no text that could arrive.
    let refused = reads(&exposures, "/x/.b%FF!z", &[]).unwrap_err();
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
}

#[test]
fn a_member_takes_its_own_cookie_from_all_that_a_browser_sends() {
    let member = |schema: Value, style| one(schema, at("/x").cookie_as("session", "a", style));
    let form = one(text(), at("/x").cookie("session", "a"));
    let cookies = |exposures: &Exposures, lines: &[&str]| {
        let lines: Vec<_> = lines.iter().map(|line| ("cookie", *line)).collect();
        reads(exposures, "/x", &lines).map_err(|why| {
            assert_eq!((why.at, why.status), (At::Cookie, StatusCode::BAD_REQUEST));
            why.message
        })
    };
    let abc = Ok(r#"{"a":"abc"}"#.to_owned());
    assert_eq!(cookies(&form, &["theme=dark; session=abc"]), abc);
    // HTTP/2 lets a client split the field, and RFC 9113 section 8.2.3 joins it.
    assert_eq!(cookies(&form, &["theme=dark", "session=abc"]), abc);
    assert_eq!(cookies(&form, &["session=abc;theme=dark;;"]), abc);
    for (raw, says) in [
        ("", ""),
        ("a=b", "a=b"),
        ("a+%2B%3B", "a++;"),
        ("\"b\"", "\"b\""),
    ] {
        let expected = Ok(json!({"a": says}).to_string());
        assert_eq!(cookies(&form, &[&format!("session={raw}")]), expected);
    }
    for (lines, why) in [
        (&["theme=dark"][..], "is missing"),
        (&["Session=abc"], "is missing"),
        (&["session"], "is missing"),
        (&["session=a; session=b"], "is there twice"),
        (&["session=a", "session=b"], "is there twice"),
        (&["session=%zz"], "is no percent-encoded UTF-8"),
        (&["session=%ff"], "is no percent-encoded UTF-8"),
    ] {
        let expected = Err(format!("session in the cookie {why}"));
        assert_eq!(cookies(&form, lines), expected, "{lines:?}");
    }
    // The cookie style and content undo no escape.
    for style in [Style::cookie(), Style::text()] {
        let expected = Ok(r#"{"a":"%2C+"}"#.into());
        let raw = member(text(), style);
        assert_eq!(cookies(&raw, &["session=%2C+"]), expected);
    }
    // One cookie of the form style holds one item.
    let items = member(list(text()), Style::form());
    says(&items.notes().join("\n"), "with more than one item");
    let several =
        "session in the cookie holds several values, and a cookie in this style holds one";
    assert_eq!(
        cookies(&items, &["session=a&session=b"]),
        Err(several.into())
    );
    assert!(cookies(&items, &["session=a; session=b"]).is_err());
    // A name that is no token, and an object that any cookie could belong to.
    says(
        &wrong(text(), at("/x").cookie("a b", "a")),
        "a cannot be the cookie a b: that is no name of a cookie (to be settled in the mapping)",
    );
    let open = json!({"type": "object", "properties": {"k": text()}, "required": ["k"]});
    says(
        &wrong(open, cookie(Style::cookie())),
        "any other cookie could be one",
    );
    let spaced = object(json!({"a b": text()}), &["a b"]);
    says(
        &wrong(spaced, cookie(Style::cookie())),
        "cannot be the cookie a b",
    );
}

/// Each rule for what a stranger can write. The message names no value.
#[test]
fn a_request_that_the_style_does_not_allow_is_refused() {
    const CODED: &str = "is no percent-encoded UTF-8";
    const STYLE: &str = "is not written as its style says";
    const ODD: &str = "has a name without a value";
    const OTHER: &str = "has a member that is not described";
    const TWICE: &str = "has a member twice";
    const NONE: &str = "the query names a parameter that is not there";
    let deep = one(words(), query(Style::deep_object()));
    let comma = one(words(), query(Style::form().exploded(false)));
    let spread = one(words(), query(Style::form()));
    let json = one(words(), query(Style::json()));
    let spaces = one(list(text()), query(Style::space_delimited()));
    let labels = one(words(), path(Style::label().exploded(true)));
    let matrix = one(words(), path(Style::matrix().exploded(true)));
    let joined = one(list(text()), path(Style::matrix()));
    let simple = one(words(), path(Style::simple().exploded(true)));
    for (exposures, target, why) in [
        (&deep, "/x?a[k]=1&a[secret]=2", OTHER),
        (&deep, "/x?a[k]=1&a[k]=2", TWICE),
        (&deep, "/x?a[k][z]=1", NONE),
        (&deep, "/x?a[]=1", OTHER),
        (&deep, "/x?a=1", NONE),
        (&deep, "/x?a%5Bk%5D=%ff", CODED),
        (&deep, "/x", "is missing"),
        (&comma, "/x?a=", ODD),
        (&comma, "/x?a=k,1,z", ODD),
        (&comma, "/x?a=k,1,k,2", TWICE),
        (&comma, "/x?a=k,1,secret,2", OTHER),
        (&comma, "/x?a=k,1&a=z,2", "is there twice"),
        (&comma, "/x?a=k,%zz", CODED),
        (&spread, "/x?k=1&secret=2", NONE),
        (&spread, "/x?k=1&k=2", TWICE),
        (&spread, "/x?=1&k=1", NONE),
        (
            &spread,
            "/x?%ff=1&k=1",
            "the query is no percent-encoded UTF-8",
        ),
        (&json, "/x?a=%7B", "cannot be read as JSON"),
        (&json, "/x?a=%7B%22k%22:1,%22k%22:2%7D", TWICE),
        (&spaces, "/x?a=b&a=c", "is there twice"),
        (&labels, "/x/k=1", STYLE),
        (&labels, "/x/.k", STYLE),
        (&labels, "/x/.k=1.k=2", TWICE),
        (&labels, "/x/.secret=1", OTHER),
        (&matrix, "/x/k=1", STYLE),
        (&matrix, "/x/;k=1;secret=2", STYLE),
        (&matrix, "/x/;k=1;k=2", TWICE),
        (&matrix, "/x/;k=1;", STYLE),
        (&joined, "/x/;b=1", STYLE),
        (&joined, "/x/;a=1;a=2", "is there twice"),
        (&simple, "/x/k", STYLE),
        (&simple, "/x/k=%ff", CODED),
    ] {
        let refused = reads(exposures, target, &[]).unwrap_err();
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{target}");
        assert!(
            refused.message.contains(why),
            "{target}: {refused}, wanted {why}"
        );
        assert!(!refused.message.contains("secret"), "{refused}");
    }
    let equals = one(words(), header(Style::simple().exploded(true)));
    for (value, why) in [("k=1=2", STYLE), ("k=1,secret=2", OTHER), ("k", STYLE)] {
        let refused = reads(&equals, "/x", &[("a", value)]).unwrap_err();
        assert_eq!(refused.at, At::Header);
        says(&refused.message, why);
    }
    let lines = one(text(), header(Style::simple()));
    let several = one(list(text()), header(Style::simple()));
    says(
        &several.notes().join("\n"),
        "callers cannot send a with a comma or = inside a piece of it",
    );
    let refused = reads(&lines, "/x", &[("a", "1"), ("a", "2")]).unwrap_err();
    says(&refused.message, "is there twice");

    // What another writer may spell differently and mean the same.
    for (exposures, target, expected) in [
        (
            &deep,
            "/x?a[k]=1+2&&a%5bz%5d",
            r#"{"a":{"k":"1 2","z":""}}"#,
        ),
        (&comma, "/x?a=k,1+%2C%2B", r#"{"a":{"k":"1 ,+"}}"#),
        (&spaces, "/x?a", r#"{"a":[""]}"#),
        (&spaces, "/x?a=b+c%20%2B%2520", r#"{"a":["b","c","+%20"]}"#),
        (&matrix, "/x/;k", r#"{"a":{"k":""}}"#),
        (&matrix, "/x/;%6B=1+2%3B", r#"{"a":{"k":"1+2;"}}"#),
        (&joined, "/x/;a=1,%2C", r#"{"a":["1",","]}"#),
        (&simple, "/x/k=1=2,z=%2C", r#"{"a":{"k":"1=2","z":","}}"#),
        (
            &json,
            "/x?a=%7B%22k%22:%22+%2B%22%7D",
            r#"{"a":{"k":" +"}}"#,
        ),
    ] {
        let read = reads(exposures, target, &[]);
        assert_eq!(read.as_deref(), Ok(expected), "{target}");
    }
}

/// RFC 9110 sections 5.3 and 5.6.1: a sender or a proxy can split a list into several lines, and
/// put space around its commas.
#[test]
fn a_list_in_several_header_lines_is_one_list() {
    let style = Style::simple;
    let texts = one(list(text()), header(style()));
    let numbers = one(list(whole()), header(style()));
    let flags = one(list(json!({"type": "boolean"})), header(style()));
    let map = one(words(), header(style()));
    let pairs = one(words(), header(style().exploded(true)));
    for (exposures, lines, expected) in [
        (&texts, &["b,c", "", "d"][..], r#"["b","c","","d"]"#),
        // The adapter sends this space as a part of the item.
        (&texts, &["b, c"], r#"["b"," c"]"#),
        (&numbers, &["1", "2"], "[1,2]"),
        (&numbers, &["1, 2 ,\t-3"], "[1,2,-3]"),
        (&flags, &["true, false", "true"], "[true,false,true]"),
        (&map, &["k,1", "z,2"], r#"{"k":"1","z":"2"}"#),
        (&pairs, &["k=1", "z=2"], r#"{"k":"1","z":"2"}"#),
    ] {
        let lines: Vec<_> = lines.iter().map(|line| ("A", *line)).collect();
        let expected = format!(r#"{{"a":{expected}}}"#);
        assert_eq!(reads(exposures, "/x", &lines), Ok(expected), "{lines:?}");
    }
    // One value cannot be in two lines, JSON text is no such list, and space is no part of a number.
    let json = one(json!({}), header(Style::json()));
    for (exposures, lines) in [
        (&one(whole(), header(style())), &["1", "2"][..]),
        (&json, &["[1", "2]"]),
        (&numbers, &["1 2"]),
        (&map, &["k,1", "k,2"]),
    ] {
        let lines: Vec<_> = lines.iter().map(|line| ("A", *line)).collect();
        assert!(reads(exposures, "/x", &lines).is_err(), "{lines:?}");
    }
}

/// OA31-059 has `name=value` for one plain value under deepObject, and OA32-031 has none.
#[tokio::test]
async fn an_older_binding_can_give_one_plain_value_under_deep_object() {
    let source = |version: &str, kind: &str, schema: Value| {
        conformant(&json!({"openbindings": "0.2.0",
            "operations": {"one": {"input": object(json!({"a": schema}), &["a"])}},
            "sources": {"api": {"kind": kind, "data": {"document": {
                "openapi": version, "info": {"title": "T", "version": "1"},
                "servers": [{"url": "https://shop.example/shop"}],
                "paths": {"/x": {"get": {
                    "parameters": [{"in": "query", "name": "a", "required": true, "style": "deepObject", "schema": schema}],
                    "responses": {"204": {"description": "Done"}}}}}}}}},
            "bindings": {"picked": {"operation": "one", "source": "api", "data": {
                "method": "get", "path": "/x", "input": {"query": {"a": "a"}}}}}}))
    };
    for (schema, value, sent) in [
        (text(), r#""b c+""#, "/shop/x?a=b%20c%2B"),
        (whole(), "7", "/shop/x?a=7"),
        (
            color(),
            r#"{"B":1,"G":2,"R":3}"#,
            "/shop/x?a%5BB%5D=1&a%5BG%5D=2&a%5BR%5D=3",
        ),
    ] {
        let document = source("3.1.2", KIND_31, schema);
        let mounts = Mounts::new(&document, ["picked"]).unwrap();
        let host = Host::mounted(mounts, Gives::One(None));
        let input = format!(r#"{{"a":{value}}}"#);
        call_with(&host, &document, "picked", Some(&input), None).await;
        assert_eq!(*host.sent.lock().unwrap(), [sent]);
        let (_, arrived) = host.reached.lock().unwrap().pop().expect("read");
        assert_eq!(arrived.unwrap().text(), input);
    }
    for (version, kind, schema) in [("3.1.2", KIND_31, list(text())), ("3.2.1", KIND_32, text())] {
        let why = reasons(Mounts::new(&source(version, kind, schema), ["picked"]));
        says(&why, "deepObject takes an object");
    }
}

#[test]
fn members_that_nobody_could_tell_apart_are_refused_by_name() {
    let open = |others: Value| json!({"type": "object", "properties": {"k": text()}, "required": ["k"], "additionalProperties": others});
    let closed = || object(json!({"k": text()}), &["k"]);
    let any = open(text());
    let both = |a, b| query(a).query_as("b", "b", b);
    let (form, deep) = (Style::form(), Style::deep_object());
    let spread = || query(form);
    let json = at("/x").querystring("a", Representation::Json);
    for (a, b, place, why) in [
        (
            any.clone(),
            any.clone(),
            both(form, form),
            "a and b cannot be told apart in the query: any other name can belong to either",
        ),
        (
            any.clone(),
            text(),
            both(form, form),
            "a and b cannot be told apart in the query: b can belong to either",
        ),
        // It names no type for others, but its callers may still send them.
        (
            open(true.into()),
            text(),
            both(form, form),
            "b can belong to either",
        ),
        (
            any.clone(),
            closed(),
            both(form, deep),
            "b[] can belong to either",
        ),
        (
            closed(),
            closed(),
            both(form, form),
            "k can belong to either",
        ),
        (
            closed(),
            text(),
            spread().query("k", "b"),
            "k can belong to either",
        ),
        (
            closed(),
            text(),
            query(deep).query("a[z]", "b"),
            "a[z] can belong to either",
        ),
        (
            text(),
            text(),
            json.query("b", "b"),
            "one is the whole query",
        ),
        (
            closed(),
            text(),
            cookie(Style::cookie()).cookie("k", "b"),
            "in the cookie: k can belong to either",
        ),
    ] {
        says(
            &made(json!({"a": a, "b": b}), &["a", "b"], place).unwrap_err(),
            why,
        );
    }
    let fixed = at("/x?k=1").query_as("a", "a", form);
    says(
        &wrong(closed(), fixed),
        "a cannot be told from k, which the query of the path fixes",
    );

    // Closed objects with other names stand side by side, and an open one stands alone.
    let other = object(json!({"z": text()}), &["z"]);
    let members = json!({"a": closed(), "b": other, "c": closed()});
    let place = both(form, form).query_as("c", "c", deep);
    let exposures = made(members, &["a", "b", "c"], place).unwrap();
    assert_eq!(
        reads(&exposures, "/x?z=2&k=1&c[k]=3", &[]).unwrap(),
        r#"{"a":{"k":"1"},"b":{"z":"2"},"c":{"k":"3"}}"#
    );
    assert_eq!(
        reads(&one(any, spread()), "/x?k=1&page=2&=3", &[]).unwrap(),
        r#"{"a":{"":"3","k":"1","page":"2"}}"#
    );
}

#[test]
fn a_style_stands_only_where_openapi_has_it() {
    const CONTENT: &str = "content has neither explode nor allowReserved";
    let (list, map) = (list(text()), color());
    let there = "OpenAPI has no style form there";
    for (schema, place, why) in [
        (text(), path(Style::form()), there),
        (text(), header(Style::form()), there),
        (
            text(),
            path(Style::cookie()),
            "OpenAPI has no style cookie there",
        ),
        (
            text(),
            query(Style::simple()),
            "OpenAPI has no style simple there",
        ),
        (
            text(),
            query(Style::label()),
            "OpenAPI has no style label there",
        ),
        (
            text(),
            header(Style::matrix()),
            "OpenAPI has no style matrix there",
        ),
        (
            map.clone(),
            cookie(Style::deep_object()),
            "OpenAPI has no style deepObject there",
        ),
        (
            text(),
            query(Style::pipe_delimited()),
            "pipeDelimited takes a list or an object",
        ),
        (
            text(),
            query(Style::space_delimited()),
            "spaceDelimited takes a list or an object",
        ),
        (
            list.clone(),
            query(Style::space_delimited().exploded(true)),
            "OpenAPI gives spaceDelimited no result with explode",
        ),
        (
            list.clone(),
            query(Style::deep_object()),
            "deepObject takes an object",
        ),
        (
            map.clone(),
            query(Style::deep_object().exploded(false)),
            "deepObject always writes each member apart",
        ),
        (
            map.clone(),
            cookie(Style::form()),
            "form cannot write an object as one cookie",
        ),
        (
            list.clone(),
            query(Style::text()),
            "content as text holds one text",
        ),
        (map.clone(), query(Style::json().exploded(true)), CONTENT),
        (text(), query(Style::text().reserved()), CONTENT),
        (
            text(),
            header(Style::simple().reserved()),
            "allowReserved has no effect for simple there",
        ),
        (
            text(),
            cookie(Style::cookie().reserved()),
            "allowReserved has no effect for cookie there",
        ),
    ] {
        let refused = wrong(schema, place);
        says(&refused, &format!("so: {why}"));
        says(&refused, "(a limit of OpenAPI)");
    }
    // A list or an object is not written in a way that its author did not see.
    for (schema, place, why) in [
        (&list, at("/x/{a}"), "a is a list, which needs a style"),
        (
            &list,
            at("/x").header("A", "a"),
            "a is a list, which needs a style",
        ),
        (
            &list,
            at("/x").cookie("a", "a"),
            "a is a list, which needs a style",
        ),
        (
            &map,
            at("/x"),
            "a is an object, which needs a style in the query",
        ),
    ] {
        says(&wrong(schema.clone(), place), why);
    }
    for (place, why) in [
        (
            at("/x").path_as("a", Style::simple()),
            "the path has no field of that name",
        ),
        (
            path(Style::simple()).path_as("a", Style::label()),
            "a has two styles",
        ),
        (
            at("/x").querystring("a", Representation::Binary),
            "cannot be the whole query as binary",
        ),
    ] {
        says(&wrong(text(), place), why);
    }
}

#[test]
fn an_edition_without_a_style_is_not_described_in_it() {
    for (edition, other, schema, place, why) in [
        (
            Edition::V31,
            Edition::V32,
            text(),
            at("/x").querystring("a", Representation::Text),
            "OpenAPI 3.1 has no querystring parameter",
        ),
        (
            Edition::V31,
            Edition::V32,
            text(),
            cookie(Style::cookie()),
            "OpenAPI 3.1 has no style cookie",
        ),
        (
            Edition::V32,
            Edition::V31,
            list(text()),
            cookie(Style::form().exploded(false)),
            "OpenAPI 3.2 has no explode: false for a cookie",
        ),
    ] {
        let exposures = one(schema, place);
        let refused = exposures.describe_for(&address(), edition).unwrap_err();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].limit, Limit::OpenApi);
        assert_eq!(refused[0].message, format!("a cannot be described: {why}"));
        exposures.describe_for(&address(), other).unwrap();
    }
}

#[test]
fn the_whole_query_is_one_value() {
    let place = at("/x")
        .querystring("a", Representation::Text)
        .accept(Loss::NoInput);
    let optional = made(json!({"a": text()}), &[], place).unwrap();
    for (target, expected) in [
        // No ? is no value, and ? alone is an empty one (OA32-014).
        ("/x", "{}"),
        ("/x?", r#"{"a":""}"#),
        // Its media type is no form, so a + is a plus.
        ("/x?a=1&b+c%26", r#"{"a":"a=1&b+c&"}"#),
    ] {
        assert_eq!(reads(&optional, target, &[]).unwrap(), expected);
    }
    let json = one(color(), at("/x").querystring("a", Representation::Json));
    for (target, why) in [
        ("/x", "the query is missing"),
        ("/x?", "the query cannot be read as JSON"),
        ("/x?%7B%ff", "the query is no percent-encoded UTF-8"),
    ] {
        let refused = reads(&json, target, &[]).unwrap_err();
        assert_eq!((refused.at, &*refused.message), (At::Query, why));
    }
}

#[tokio::test]
async fn a_part_of_the_path_can_mix_fixed_text_with_fields() {
    for (path, input, target) in [
        ("/x/{a}.json", r#"{"a":"b"}"#, "/x/b.json"),
        ("/x/{a}.json", r#"{"a":"b.json"}"#, "/x/b.json.json"),
        ("/x/{a}.json", r#"{"a":"b/c"}"#, "/x/b%2Fc.json"),
        ("/x/v{a}", r#"{"a":"v"}"#, "/x/vv"),
        ("/x/{a}:cancel", r#"{"a":":cancel"}"#, "/x/%3Acancel:cancel"),
        ("/x/(a={a})/y", r#"{"a":"."}"#, "/x/(a=.)/y"),
    ] {
        let exposures = one(text(), at(path));
        for edition in BOTH {
            let (head, arrived) = sends(&exposures, *edition, input).await.unwrap();
            assert_eq!(wire(&head, ""), target);
            assert_eq!(arrived, input);
        }
    }
    let file = one(text(), at("/x/{a}.json"));
    let read = |target: &str| reads(&file, target, &[]).map_err(|why| why.status);
    assert_eq!(read("/x/b%2Ejson"), Ok(r#"{"a":"b"}"#.into()));
    for none in [
        "/x/.json",
        "/x/b.JSON",
        "/x/b",
        "/x/b.json/c",
        "/x/b%252Ejson",
    ] {
        assert_eq!(read(none), Err(StatusCode::NOT_FOUND), "{none}");
    }

    // The field keeps its raw text, so a bad escape stays one and %2E is no delimiter.
    for bad in ["/x/a%+1.json", "/x/%+A.json", "/x/%zz.json", "/x/%ff.json"] {
        assert_eq!(read(bad), Err(StatusCode::BAD_REQUEST), "{bad}");
    }
    let labels = one(
        list(text()),
        at("/x/{a}!z").path_as("a", Style::label().exploded(true)),
    );
    for (target, expected) in [
        ("/x/.a%2Eb!z", r#"{"a":["a.b"]}"#),
        ("/x/.a.b%21!z", r#"{"a":["a","b!"]}"#),
    ] {
        assert_eq!(reads(&labels, target, &[]).as_deref(), Ok(expected));
    }

    let pair = |path: &str, a: Value| made(json!({"a": a, "b": text()}), &["a", "b"], at(path));
    for (path, a, input, target) in [
        ("/x/v{a}.{b}", whole(), r#"{"a":1,"b":"2.3"}"#, "/x/v1.2.3"),
        ("/x/{a},{b}", text(), r#"{"a":",","b":"c,"}"#, "/x/%2C,c%2C"),
        // Escaped fixed text counts by what it says, and none of these can say it.
        (
            "/x/{a}%2E{b}",
            whole(),
            r#"{"a":-1,"b":"5.x"}"#,
            "/x/-1%2E5.x",
        ),
        (
            "/x/{a}%2C%2c{b}",
            number(),
            r#"{"a":1.5,"b":",x"}"#,
            "/x/1.5%2C%2c%2Cx",
        ),
        (
            "/x/{a}%C3%A9{b}",
            number(),
            r#"{"a":1.5,"b":"é"}"#,
            "/x/1.5%C3%A9%C3%A9",
        ),
    ] {
        let exposures = pair(path, a).unwrap();
        let (head, arrived) = sends(&exposures, Edition::V32, input).await.unwrap();
        assert_eq!((&*wire(&head, ""), &*arrived), (target, input));
    }
    // A list writes its own comma as it is, so an escaped one ends it.
    let items = json!({"a": list(whole()), "b": text()});
    let place = at("/x/{a}%2C{b}").path_as("a", Style::simple());
    let exposures = made(items.clone(), &["a", "b"], place).unwrap();
    let input = r#"{"a":[1,2],"b":"3,4"}"#;
    let (head, arrived) = sends(&exposures, Edition::V32, input).await.unwrap();
    assert_eq!((&*wire(&head, ""), &*arrived), ("/x/1,2%2C3%2C4", input));
    let place = at("/x/{a},{b}").path_as("a", Style::simple());
    let why = made(items, &["a", "b"], place).unwrap_err();
    says(&why, "{a} can itself hold the text ,");
    let place = at("/x/{a}%2E{b}").path_as("a", Style::label().exploded(true));
    let items = json!({"a": list(whole()), "b": text()});
    says(
        &made(items, &["a", "b"], place).unwrap_err(),
        "{a} can itself hold the text %2E",
    );
    let flag = json!({"type": "boolean"});
    for (path, a, why) in [
        ("/x/{a}%2E{b}", number(), "{a} can itself hold the text %2E"),
        ("/x/{a}%2e{b}", number(), "{a} can itself hold the text %2e"),
        (
            "/x/{a}%2E%35{b}",
            number(),
            "{a} can itself hold the text %2E%35",
        ),
        ("/x/{a}%2D{b}", whole(), "{a} can itself hold the text %2D"),
        ("/x/{a}%74{b}", flag, "{a} can itself hold the text %74"),
        // A text says every octet, and those that are no letter in just this way.
        ("/x/{a}%2C{b}", text(), "{a} can itself hold the text %2C"),
        (
            "/x/{a}%C3%A9{b}",
            text(),
            "{a} can itself hold the text %C3%A9",
        ),
        ("/x/{a}.{b}", text(), "{a} can itself hold the text ."),
        ("/x/{a}-to-{b}", text(), "{a} can itself hold the text -to-"),
        ("/x/{a}.{b}", number(), "{a} can itself hold the text ."),
        (
            "/x/{a}{b}",
            whole(),
            "two fields in one part of a path need fixed text between them",
        ),
        ("/x/{a}?{b}", whole(), "is no fixed text"),
        ("/x/{a", whole(), "each part of a path"),
        ("/x/{a}}", whole(), "each part of a path"),
        ("/x/{a} b", whole(), "each part of a path"),
    ] {
        says(&pair(path, a).unwrap_err(), why);
    }
}

#[test]
fn a_mixed_part_and_another_path_are_kept_apart() {
    let member = |name: &str| json!({"input": object(json!({(name): text()}), &[name])});
    let document =
        document(json!({"one": member("a"), "two": member("b"), "none": {"input": false}}));
    let two = |one: &str, two: &str| set(&document, vec![("one", at(one)), ("two", at(two))]);
    for other in ["/x/{b}", "/x/v{b}", "/x/{b}.x.json"] {
        says(&reasons(two("/x/{a}.json", other)), "some requests fit");
    }
    says(
        &reasons(two("/x/{a}.json", "/x/{b}.json")),
        "GET /x/{a}.json is one and two",
    );
    let apart = two("/x/{a}.json", "/x/{b}.xml").unwrap();
    assert_eq!(reads(&apart, "/x/c.json", &[]).unwrap(), r#"{"a":"c"}"#);
    // Fixed text wins, as OpenAPI has it.
    let places = vec![("one", at("/x/{a}.json")), ("none", at("/x/all.json"))];
    let fixed = set(&document, places).unwrap();
    says(
        &fixed.notes().join("\n"),
        "a caller cannot ask for what /x/all.json says",
    );
    for (path, key) in [("/x/all.json", "none"), ("/x/any.json", "one")] {
        match fixed.find(&Method::GET, path) {
            Found::One(found) => assert_eq!(found.operation(), key),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_query_in_the_path_belongs_to_every_request() {
    let exposures = one(text(), at("/x?view=all+b&flag").query("a", "a"));
    assert_eq!(exposures.get("one").unwrap().path(), "/x");
    let input = r#"{"a":"c"}"#;
    for edition in BOTH {
        let described = exposures.describe_for(&address(), *edition).unwrap();
        assert!(described.openapi["paths"]["/x?view=all+b&flag"].is_object());
        let (head, arrived) = sends(&exposures, *edition, input).await.unwrap();
        assert_eq!(wire(&head, ""), "/x?view=all+b&flag&a=c");
        assert_eq!(arrived, input);
    }
    assert!(reads(&exposures, "/x?a=c&flag=&view=all%20b", &[]).is_ok());
    for query in [
        "a=c",
        "a=c&view=all+b",
        "a=c&flag&view=other",
        "a=c&flag&view=all+b&view=all+b",
        "a=c&flag=1&view=all+b",
    ] {
        let refused = reads(&exposures, &format!("/x?{query}"), &[]).unwrap_err();
        says(
            &refused.message,
            "the query does not have what this address fixes",
        );
    }
    for (path, why) in [
        (
            "/x?view={b}",
            "view={b} in the query of the path is no fixed text",
        ),
        ("/x?view=%zz", "is no fixed text"),
        ("/x?view=1&view=2", "has view twice"),
        (
            "/x?a=1",
            "a cannot be told from a, which the query of the path fixes",
        ),
        (
            "/x?%61=1",
            "a cannot be told from a, which the query of the path fixes",
        ),
    ] {
        says(&wrong(text(), at(path).query("a", "a")), why);
    }
    // The kind puts the member's own pair where the key has it (OA31-091).
    let own = one(text(), at("/x?a={a}").query("a", "a"));
    let (head, arrived) = sends(&own, Edition::V31, input).await.unwrap();
    assert_eq!((&*wire(&head, ""), &*arrived), ("/x?a=c", input));
}

#[tokio::test]
async fn what_an_object_cannot_say_outside_the_body_is_a_named_loss() {
    let optional = || object(json!({"k": text()}), &[]);
    let place = query(Style::deep_object());
    says(
        &wrong(
            object(json!({"k": {"type": ["string", "null"]}}), &["k"]),
            place.clone(),
        ),
        "a null inside a is left out. Accept Loss::Blank",
    );
    let place = place.accept(Loss::NoInput);
    says(
        &made(json!({"a": optional()}), &[], place).unwrap_err(),
        "null and an empty object as a arrive as left out. Accept Loss::Blank",
    );
    // JSON text says both.
    let members = json!({"a": optional(), "b": {"type": ["array", "null"]}});
    let place = query(Style::json()).query_as("b", "b", Style::json());
    let exposures = made(members, &["a", "b"], place).unwrap();
    for input in [r#"{"a":{},"b":[]}"#, r#"{"a":{"k":"x"},"b":null}"#] {
        for edition in BOTH {
            let (_, arrived) = sends(&exposures, *edition, input).await.unwrap();
            assert_eq!(arrived, input);
        }
    }
    for (schema, why) in [
        (
            json!({"type": "object"}),
            "a cannot stand in the query: it is of type object",
        ),
        (
            object(json!({"k": list(text())}), &["k"]),
            "it is of type object, and a member is of type array",
        ),
        (
            json!({"type": "object", "anyOf": [true], "properties": {"k": text()}}),
            "it is of type object, and its schema uses anyOf",
        ),
    ] {
        says(&wrong(schema.clone(), query(Style::deep_object())), why);
        one(schema, query(Style::json()));
    }
}

#[test]
fn a_large_or_deep_value_is_refused_and_nothing_stops() {
    let exposures = one(json!({}), query(Style::json()));
    let one = exposures.get("one").unwrap();
    let decode = |query: &str, limits| {
        let head = get(Method::GET, &format!("/shop/x?a={query}"));
        let read = one.decode(&head, "/x", b"", limits).map_err(|why| {
            assert_eq!(why.status, StatusCode::BAD_REQUEST);
            why.at
        });
        read.map(|input| input.expect("an input").text().into_owned())
    };
    let mut small = JsonLimits::default();
    small.max_depth = 8;
    small.max_bytes = 64;
    let deep = |levels: usize| format!("{}{}", "%5B".repeat(levels), "%5D".repeat(levels));
    assert!(decode(&deep(6), small).is_ok());
    // The limits hold for the value as it was sent, not for the input around it.
    assert!(decode(&deep(8), small).is_ok());
    assert_eq!(decode(&deep(9), small), Err(At::Query));
    let long = |length: usize| format!("%22{}%22", "b".repeat(length));
    assert!(decode(&long(58), small).is_ok());
    assert_eq!(decode(&long(59), small), Err(At::Query));
    assert_eq!(decode(&long(70), small), Err(At::Query));
    assert_eq!(decode(&deep(10_500), JsonLimits::default()), Err(At::Query));
}

/// `items` says nothing of the places that `prefixItems` speaks of, so each of those has to be of
/// the same type. Otherwise `["7"]` would arrive as `[7]`.
#[test]
fn the_first_items_of_a_list_count_as_well() {
    let list = |first: Value| json!({"type": "array", "prefixItems": [first], "items": whole(), "minItems": 1});
    let mixed = "its items are not all strings, all numbers or all booleans";
    for first in [
        text(),
        json!({"type": ["string", "integer", "null"]}),
        json!({}),
        json!({"type": "object"}),
    ] {
        says(&wrong(list(first.clone()), query(Style::form())), mixed);
        // Its JSON text holds any list.
        let json = one(list(first), query(Style::json()));
        let read = reads(&json, "/x?a=%5B%227%22%2C8%5D", &[]);
        assert_eq!(read.as_deref(), Ok(r#"{"a":["7",8]}"#));
    }
    let gap = list(json!({"type": ["integer", "null"]}));
    says(&wrong(gap.clone(), query(Style::form())), "a null inside a");
    one(gap, query(Style::form()).accept(Loss::Blank));
    // An integer is a number too.
    for (first, items) in [(whole(), number()), (number(), whole())] {
        let mut list = list(first);
        list["items"] = items;
        let read = reads(&one(list, query(Style::form())), "/x?a=7&a=1.5", &[]);
        assert_eq!(read.as_deref(), Ok(r#"{"a":[7,1.5]}"#));
    }
}
