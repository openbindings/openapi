//! Expectations come from RFC 2046, RFC 7578, RFC 2183, the OpenAPI texts, the kinds' own
//! conformance vectors, and bodies made by other software.
use super::*;
use crate::form::{
    Joined, Member,
    tests::{
        EDITIONS, HALVES, MIB, WHOLE, fields, json_text, list, made, number, octets, sent, sorted,
        takes_linear_time, text, vector,
    },
};
use crate::text::Scalar;
use openbindings::JsonLimits;
use serde_json::{Value, json};

fn named(members: Vec<(&str, Member)>) -> Parts {
    Parts::Named(fields(members))
}
fn every(item: Item) -> Parts {
    Parts::Unnamed(Positions::every(item))
}
fn nested(parts: Parts) -> Item {
    Content::Parts(Box::new(parts)).into()
}
fn of(item: Item, media: &[&str]) -> Item {
    let media = media.iter().map(|it| MediaType::parse(it).unwrap());
    Item {
        media: media.collect(),
        ..item
    }
}
fn headed(item: Item, names: &[&str]) -> Item {
    Item {
        headers: names.iter().map(|it| it.to_string()).collect(),
        ..item
    }
}
fn encoded(coding: &str) -> Item {
    Content::Encoded(coding.into()).into()
}
const FORM: &str = "multipart/form-data; boundary=B";
const MIXED: &str = "multipart/mixed; boundary=B";

fn read_as(media: &str, body: &[u8], parts: &Parts) -> Result<Body, Refused> {
    read(media, body, parts, &FormLimits::default())
}
fn value(media: &str, body: &[u8], parts: &Parts) -> Result<String, String> {
    match read_as(media, body, parts) {
        Ok(body) => Ok(body.value.text().into_owned()),
        Err(why) => {
            let status = if why.at == At::Media { 415 } else { 400 };
            assert_eq!(why.status.as_u16(), status);
            Err(why.message)
        }
    }
}
/// The parts of a form, each with its header fields after the name and its content.
fn form(parts: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut body = String::new();
    for (name, more, content) in parts {
        body += &format!(
            "--B\r\nContent-Disposition: form-data; name=\"{name}\"{more}\r\n\r\n{content}\r\n"
        );
    }
    (body + "--B--\r\n").into_bytes()
}
#[test]
fn the_vectors_of_both_kinds_are_read_back() {
    let one = Member::One;
    let joined = || Item::from(Content::Joined(',', Joined::List(Scalar::String)));
    let in_order = |prefix: Vec<(&str, Item)>, rest: Vec<(&str, Item)>| {
        let entry = |(name, item): (&str, Item)| BTreeMap::from([(name.to_owned(), item)]);
        Parts::NamedInOrder(Positions {
            prefix: prefix.into_iter().map(entry).collect(),
            rest: (!rest.is_empty()).then(|| {
                rest.into_iter()
                    .map(|(name, it)| (name.to_owned(), it))
                    .collect()
            }),
        })
    };
    let plain = |item| of(item, &["text/plain"]);
    let positions = |prefix, rest| Parts::Unnamed(Positions { prefix, rest });
    for (id, parts) in [
        (
            "Q074",
            named(vec![
                ("bytes", one(octets())),
                ("omit", one(text())),
                ("tag", list(text())),
            ]),
        ),
        ("Q075", named(vec![("p", one(encoded("base64")))])),
        ("Q179", named(vec![("v", one(text()))])),
        ("Q194", named(vec![("file", list(octets()))])),
        ("Q220", named(vec![("p", one(text()))])),
        (
            "Q242",
            named(vec![
                ("file", one(octets())),
                ("ids", list(text())),
                ("meta", one(json_text())),
                ("tags", one(joined())),
            ]),
        ),
        ("Q283", named(vec![("f", one(headed(text(), &["X-Part"])))])),
        ("Q289", named(vec![("v", one(text()))])),
        ("Q290", named(vec![("v", one(text()))])),
        ("Q295", named(vec![("v", one(plain(encoded("base64"))))])),
        (
            "Q309",
            named(vec![
                ("file", one(octets())),
                ("meta", one(json_text())),
                ("n", one(number())),
            ]),
        ),
        (
            "Q325",
            named(vec![("_charset_", one(text())), ("note", one(text()))]),
        ),
        (
            "Q326",
            named(vec![
                ("_charset_", one(text())),
                ("note", one(of(text(), &["text/plain; charset=utf-8"]))),
            ]),
        ),
        (
            "Q337",
            named(vec![
                ("file", one(octets())),
                ("items", list(of(octets(), &["image/png"]))),
                ("note", one(plain(octets()))),
            ]),
        ),
        (
            "Q347",
            named(vec![
                ("caption", one(text())),
                ("photo", one(of(octets(), &["image/png", "image/jpeg"]))),
            ]),
        ),
        (
            "Q348",
            named(vec![("photo", one(of(octets(), &["image/*"])))]),
        ),
        ("Q491", named(vec![("file", list(octets()))])),
        ("Q492", named(vec![("file", one(octets()))])),
        ("Q493", named(vec![("file", one(octets()))])),
        ("Q32-033", in_order(vec![("name", json_text())], vec![])),
        ("Q32-060", named(vec![("tags", list(text()))])),
        (
            "Q32-100",
            named(vec![(
                "inner",
                one(Content::Form(fields(vec![("a", one(text()))])).into()),
            )]),
        ),
        (
            "Q32-220",
            positions(vec![json_text(), of(octets(), &["image/*"])], None),
        ),
        (
            "Q32-223",
            positions(vec![text(), number(), octets()], Some(json_text())),
        ),
        ("Q32-224", positions(vec![text()], Some(json_text()))),
        (
            "Q32-225",
            positions(
                vec![of(text(), &["text/html"])],
                Some(of(text(), &["text/css", "text/javascript"])),
            ),
        ),
        ("Q32-226", every(text())),
        (
            "Q32-230",
            in_order(vec![], vec![("a", json_text()), ("b", text())]),
        ),
        (
            "Q32-232",
            named(vec![(
                "file",
                list(nested(positions(vec![json_text()], Some(text())))),
            )]),
        ),
        ("Q32-235", every(encoded("base64"))),
        (
            "Q32-237",
            in_order(vec![("a", json_text())], vec![("tags", json_text())]),
        ),
        ("Q32-239", in_order(vec![("tags", joined())], vec![])),
        ("Q32-251", every(nested(every(json_text())))),
        (
            "Q32-267",
            every(headed(
                of(text(), &["text/html", "text/css"]),
                &["Content-Location"],
            )),
        ),
        (
            "Q32-270",
            named(vec![(
                "file",
                list(nested(every(headed(json_text(), &["X-Kind"])))),
            )]),
        ),
        (
            "Q32-284",
            in_order(vec![("a", text()), ("file", octets())], vec![]),
        ),
    ] {
        let (media, body, mut input) = vector(id);
        // `null` is not written as a member of a form, so it comes back as left out.
        if let Some(members) = input["body"].as_object_mut() {
            members.retain(|_, it| !it.is_null());
        }
        let read = read_as(&media, &body, &parts).unwrap_or_else(|why| panic!("{id}: {why}"));
        assert_eq!(read.value.text(), sorted(&input["body"]), "{id}");
        for it in &read.parts {
            let headers = &input["partHeaders"][&it.at];
            let same = |(name, value): &(String, String)| {
                (headers.as_object().unwrap().iter())
                    .any(|(given, text)| given.eq_ignore_ascii_case(name) && text == value)
            };
            assert_eq!(
                headers.as_object().map_or(0, |all| all.len()),
                it.headers.len(),
                "{id}"
            );
            assert!(it.headers.iter().all(same), "{id}");
        }
    }
}

#[test]
fn file_names_stand_as_they_were_given() {
    let files = named(vec![("file", list(octets()))]);
    for (id, names) in [
        ("Q491", vec!["a.bin", "blob"]),
        ("Q492", vec!["résumé.pdf"]),
        ("Q493", vec![r#"a\"b.csv"#]),
    ] {
        let (media, body, _) = vector(id);
        let read = read_as(&media, &body, &files).unwrap();
        let found: Vec<_> = read
            .parts
            .iter()
            .filter_map(|it| it.filename.as_deref())
            .collect();
        assert_eq!(found, names, "{id}");
    }
}

#[test]
fn forms_by_other_software_say_what_was_put_in() {
    let one = Member::One;
    let python = named(vec![
        ("note", one(text())),
        ("empty", one(text())),
        ("meta", one(json_text())),
        ("file", one(text())),
    ]);
    let (media, body) = made("python-form");
    let read = read_as(&media, &body, &python).unwrap();
    // The octets of a part end before the line break of the next boundary, and the start of
    // a boundary is no boundary.
    assert_eq!(
        read.value.text(),
        r#"{"empty":"","file":"--=_python\r\n-- not it\r\n","meta":{"n": 1.50},"note":"one\r\ntwo\r\n"}"#
    );
    assert_eq!(read.parts[3].filename.as_deref(), Some("a b;c.txt"));

    let node = named(vec![
        ("note", one(text())),
        ("tag", list(text())),
        ("meta", one(json_text())),
        (
            "file",
            list(of(octets(), &["image/png", "application/octet-stream"])),
        ),
    ]);
    let (media, body) = made("node-form");
    let read = read_as(&media, &body, &node).unwrap();
    // The HTML Standard makes each line break of a text CR LF before it is sent.
    assert_eq!(
        read.value.text(),
        r#"{"file":["AP8NCi0tDQo=",""],"meta":{"n":1.50},"note":"one\r\ntwo\r\né","tag":["x",""]}"#
    );
    let said: Vec<_> = (read.parts.iter())
        .map(|it| (&*it.at, it.filename.as_deref(), it.media.as_deref()))
        .collect();
    assert_eq!(
        said,
        [
            ("/note", None, None),
            ("/tag/0", None, None),
            ("/tag/1", None, None),
            ("/meta", Some("meta.json"), Some("application/json")),
            ("/file/0", Some("naïve %221%22.png"), Some("image/png")),
            ("/file/1", None, Some("application/octet-stream")),
        ]
    );

    let curl = named(vec![
        ("note", one(text())),
        ("meta", one(json_text())),
        ("file", one(octets())),
        ("text", one(of(octets(), &["*/*"]))),
    ]);
    let (media, body) = made("curl-form");
    let read = read_as(&media, &body, &curl).unwrap();
    assert_eq!(
        read.value.text(),
        r#"{"file":"AP8NCi0tDQo=","meta":{"n":1},"note":"one;two","text":"AP8NCi0tDQo="}"#
    );
    assert_eq!(read.parts[2].filename.as_deref(), Some(r"a%22b\c.bin"));

    let (media, body) = made("python-folded");
    let file = named(vec![("file", one(text()))]);
    let read = read_as(&media, &body, &file).unwrap();
    assert_eq!(
        read.parts[0].filename.as_deref(),
        Some("a name that ends past the fold.txt")
    );

    let mixed = Parts::Unnamed(Positions {
        prefix: vec![
            json_text(),
            headed(of(text(), &["text/html"]), &["content-location"]),
        ],
        rest: Some(text()),
    });
    let (media, body) = made("python-mixed");
    let read = read_as(&media, &body, &mixed).unwrap();
    assert_eq!(read.value.text(), r#"[{"title":"Ä"},"<p>","plain"]"#);
    assert_eq!(
        read.parts[1].headers,
        [("content-location".to_owned(), "/page.html".to_owned())]
    );
}

#[test]
fn what_other_software_adds_against_the_description_is_refused() {
    let file = named(vec![("file", Member::One(text()))]);
    let extended =
        "the body has a part 0 with an extended name alone, which RFC 7578 section 4.2 forbids";

    for (name, parts, why) in [
        ("python-filename-star", &file, extended),
        ("python-filename-pieces", &file, extended),
        // RFC 2046 section 5.1 asks for at least one part.
        ("node-form-empty", &file, "the body has no part"),
    ] {
        let (media, body) = made(name);
        assert_eq!(value(&media, &body, parts).unwrap_err(), why, "{name}");
    }
    // Outside a form a transfer coding is undone (RFC 2045 section 6.2).
    let (media, body) = made("python-base64");
    assert_eq!(
        value(&media, &body, &every(octets())).unwrap(),
        r#"["AP8="]"#
    );
    // Where the description states the coding, the text stays as it was sent, with the line
    // break that Python ends it with.
    let (media, body) = made("python-base64");
    assert_eq!(
        value(&media, &body, &every(encoded("BASE64"))).unwrap(),
        r#"["AP8=\r\n"]"#
    );
}

#[test]
fn framing_follows_rfc_2046() {
    let texts = every(text());
    for (body, expected) in [
        ("--B\r\n\r\na\r\n--B--", Ok(r#"["a"]"#)),
        ("--B\r\n\r\na\r\n--B--\r\n", Ok(r#"["a"]"#)),
        (
            "--B\r\n\r\na\r\n--B--\r\nepilogue\r\n--B\r\n",
            Ok(r#"["a"]"#),
        ),
        (
            "preamble --B\r\n--A\r\n--B\r\n\r\na\r\n--B--",
            Ok(r#"["a"]"#),
        ),
        ("\r\n--B\r\n\r\na\r\n--B--", Ok(r#"["a"]"#)),
        // Padding by a transport.
        (
            "--B \t\r\n\r\na\r\n--B  \r\n\r\nb\r\n--B-- \t",
            Ok(r#"["a","b"]"#),
        ),
        // An empty part, and one of nothing but line breaks.
        (
            "--B\r\n\r\n\r\n--B\r\n\r\n\r\n\r\n\r\n--B--",
            Ok(r#"["","\r\n\r\n"]"#),
        ),
        // The grammar lets a part without content leave the blank line out.
        ("--B\r\nContent-Type: text/plain\r\n--B--", Ok(r#"[""]"#)),
        // Only a line break before it makes a boundary.
        (
            "--B\r\n\r\na--B--b\n--B--\r--B\r\n --B\r\n--A\r\n--B--",
            Ok(r#"["a--B--b\n--B--\r--B\r\n --B\r\n--A"]"#),
        ),
        ("", Err("the body ends without its last boundary")),
        (
            "--B",
            Err("the body has a line that begins with the boundary and goes on otherwise"),
        ),
        (
            "--B-",
            Err("the body has a line that begins with the boundary and goes on otherwise"),
        ),
        ("--B\r\n", Err("the body ends without its last boundary")),
        (
            "--B\r\n\r\na",
            Err("the body ends without its last boundary"),
        ),
        (
            "--B\r\n\r\na\r\n--B\r\n",
            Err("the body ends without its last boundary"),
        ),
        (
            "--B\r\n\r\na\n--B--",
            Err("the body ends without its last boundary"),
        ),
        ("--B--", Err("the body has no part")),
        (
            "--B--x",
            Err("the body has a line that begins with the boundary and goes on otherwise"),
        ),
        (
            "--B\r\n\r\na\r\n--Bee\r\n--B--",
            Err("the body has a line that begins with the boundary and goes on otherwise"),
        ),
        (
            "--B\r\nno field\r\n\r\na\r\n--B--",
            Err("the body has a part 0 whose header fields cannot be read"),
        ),
        (
            "--B\r\n folded: x\r\n\r\na\r\n--B--",
            Err("the body has a part 0 whose header fields cannot be read"),
        ),
        (
            "--B\r\nX: a\nY: b\r\n\r\na\r\n--B--",
            Err("the body has a part 0 whose header fields cannot be read"),
        ),
        (
            "--B\r\nX : a\r\n\r\na\r\n--B--",
            Err("the body has a part 0 whose header fields cannot be read"),
        ),
        (
            "--B\r\nX: \0\r\n\r\na\r\n--B--",
            Err("the body has a part 0 whose header fields cannot be read"),
        ),
        (
            "--B\r\nContent-Type: text/plain\r\ncontent-type: text/plain\r\n\r\na\r\n--B--",
            Err("/0 in the body has a header field twice"),
        ),
    ] {
        assert_eq!(
            value(MIXED, body.as_bytes(), &texts),
            expected.map(str::to_owned).map_err(str::to_owned),
            "{body:?}"
        );
    }
}

/// A body that was cut off anywhere is refused, whatever its last part would have held.
#[test]
fn a_body_that_was_cut_off_is_refused_at_every_length() {
    let parts = named(vec![
        ("note", Member::One(text())),
        ("tag", list(text())),
        ("meta", Member::One(json_text())),
        ("file", list(of(octets(), &["*/*"]))),
        ("text", Member::One(of(octets(), &["*/*"]))),
    ]);
    for name in ["node-form", "curl-form"] {
        let (media, body) = made(name);
        let marker = MediaType::parse(&media).unwrap();
        let last = format!("--{}--", marker.parameter("boundary").unwrap());
        let end = body.len()
            - (body.windows(last.len()).rev())
                .position(|window| window == last.as_bytes())
                .unwrap();
        for length in 0..end {
            assert!(
                read_as(&media, &body[..length], &parts).is_err(),
                "{name} {length}"
            );
        }
        assert!(read_as(&media, &body[..end], &parts).is_ok(), "{name}");
    }
}

#[test]
fn the_media_type_names_one_boundary() {
    let texts = every(text());
    let marked = "the body needs a multipart type as described, with one boundary";
    let longest = "b".repeat(70);
    for (boundary, body) in [
        ("\"a b\"", "a b"),
        ("\"'()+_,-./:=?\"", "'()+_,-./:=?"),
        (&*longest, &*longest),
    ] {
        let body = format!("--{body}\r\n\r\nx\r\n--{body}--");
        let media = format!("Multipart/Mixed; Boundary={boundary}");
        assert_eq!(value(&media, body.as_bytes(), &texts).unwrap(), r#"["x"]"#);
    }
    let long = format!("multipart/mixed; boundary={longest}b");
    for media in [
        "multipart/mixed",
        "multipart/mixed; boundary=\"\"",
        "multipart/mixed; boundary=\"B \"",
        "multipart/mixed; boundary=\"B\u{e9}\"",
        "multipart/mixed; boundary=B; boundary=B",
        "multipart/form-data; boundary=B",
        "text/plain; boundary=B",
        "nonsense",
        &long,
    ] {
        assert_eq!(
            value(media, b"--B\r\n\r\nx\r\n--B--", &texts).unwrap_err(),
            marked,
            "{media}"
        );
    }
    assert_eq!(
        value(
            MIXED,
            &form(&[("a", "", "x")]),
            &named(vec![("a", Member::One(text()))])
        )
        .unwrap_err(),
        marked
    );
}

#[test]
fn a_disposition_names_one_field_and_one_file() {
    let parts = named(vec![("a", Member::One(text()))]);
    let with = |disposition: &str| {
        let body = format!("--B\r\n{disposition}\r\n\r\nx\r\n--B--");
        read_as(FORM, body.as_bytes(), &parts)
            .map(|body| body.parts[0].filename.clone())
            .map_err(|why| why.message)
    };
    let file = |name: &str| Ok(Some(name.to_owned()));
    for (disposition, name) in [
        ("Content-Disposition: form-data; name=\"a\"", Ok(None)),
        ("CONTENT-DISPOSITION:Form-Data;NAME=a", Ok(None)),
        (
            "Content-Disposition: form-data ; name=a ; size=3;",
            Ok(None),
        ),
        (
            "Content-Disposition: form-data; filename=\"\"; name=\"a\"",
            file(""),
        ),
        (
            "Content-Disposition: form-data; name=\"a\"; filename=\"x; name=b\"",
            file("x; name=b"),
        ),
        (
            "Content-Disposition: form-data; name=\"a\"; filename=\"\\\\\"",
            file("\\\\"),
        ),
        (
            "Content-Disposition: form-data; name=\"a\"; filename=t.txt",
            file("t.txt"),
        ),
        // RFC 2045 section 5.1 lets these stand without quotation marks, and HTTP does not.
        (
            "Content-Disposition: form-data; name=\"a\"; filename=a{1}.txt",
            file("a{1}.txt"),
        ),
        (
            "Content-Disposition: form-data; name=\"a\";\r\n\tfilename=\"t\"",
            file("t"),
        ),
    ] {
        assert_eq!(with(disposition), name, "{disposition}");
    }
    let unnamed = "the body has a part 0 without a Content-Disposition that names its field";
    let twice = "the body has a part 0 with two names";
    let extended =
        "the body has a part 0 with an extended name alone, which RFC 7578 section 4.2 forbids";
    for (disposition, why) in [
        ("X: y", unnamed),
        ("Content-Disposition: form-data", unnamed),
        ("Content-Disposition: attachment; name=\"a\"", unnamed),
        ("Content-Disposition: form-data; filename=\"a\"", unnamed),
        ("Content-Disposition: form-data; name=\"a", unnamed),
        ("Content-Disposition: form-data; name=\"a\\\"", unnamed),
        ("Content-Disposition: form-data; name=\"a\"b", unnamed),
        ("Content-Disposition: form-data; name=", unnamed),
        ("Content-Disposition: form-data; name", unnamed),
        (
            "Content-Disposition: form-data; name=\"a\"; filename =\"x\"",
            unnamed,
        ),
        ("Content-Disposition: form-data; size; name=\"a\"", unnamed),
        (
            "Content-Disposition: form-data; name=\"a\"; name=\"a\"",
            twice,
        ),
        (
            "Content-Disposition: form-data; name=\"a\"; filename=x; FileName=y",
            twice,
        ),
        (
            "Content-Disposition: form-data; name=\"a\"; filename*=utf-8''x",
            extended,
        ),
        ("Content-Disposition: form-data; name*=utf-8''a", extended),
        (
            "Content-Disposition: form-data; name=\"secret\"",
            "the body has a field that is not described",
        ),
        (
            "Content-Disposition: form-data; name=\"A\"",
            "the body has a field that is not described",
        ),
        (
            "Content-Disposition: form-data; name=\"\\a\"",
            "the body has a field that is not described",
        ),
        (
            "Content-Disposition: form-data; name=\"a\"\r\nContent-Disposition: form-data; name=\"a\"",
            "the body has a header field twice",
        ),
    ] {
        assert_eq!(with(disposition).unwrap_err(), why, "{disposition}");
    }
}

#[test]
fn a_part_fits_its_description_or_nothing_is_read() {
    let ty = |media: &str| format!("\r\nContent-Type: {media}");
    let coding = |coding: &str| format!("\r\nContent-Transfer-Encoding: {coding}");
    let media = "/a in the body has another media type than its description";
    let transfer = "/a in the body has another Content-Transfer-Encoding than its description";
    let charset = "/a in the body is not text in its charset";
    let exact = of(text(), &["text/plain; charset=utf-8"]);
    for (item, more, content, expected) in [
        // RFC 7578 section 4.4: no Content-Type is text/plain.
        (text(), String::new(), "é", Ok("\"é\"")),
        (json_text(), String::new(), "1", Err(media)),
        (octets(), String::new(), "1", Err(media)),
        (text(), ty("TEXT/PLAIN; Charset=UTF-8"), "é", Ok("\"é\"")),
        (text(), ty("text/plain; charset=us-ascii"), "e", Ok("\"e\"")),
        (
            text(),
            ty("text/plain; charset=us-ascii"),
            "é",
            Err(charset),
        ),
        (
            text(),
            ty("text/plain; charset=latin1"),
            "e",
            Err("/a in the body has a charset that is not read here"),
        ),
        (text(), ty("text/html"), "e", Err(media)),
        // The form's charset is UTF-8, so these say what is described.
        (exact.clone(), ty("text/plain"), "é", Ok("\"é\"")),
        (exact.clone(), String::new(), "é", Ok("\"é\"")),
        (
            exact.clone(),
            ty("text/plain; charset=us-ascii"),
            "e",
            Err(media),
        ),
        // XML and style sheets name their own encoding, in a form too.
        (
            of(text(), &["text/xml"]),
            ty("text/xml"),
            "<é/>",
            Ok("\"<é/>\""),
        ),
        (
            of(text(), &["text/xml"]),
            ty("text/xml"),
            "<?xml version='1.0' encoding='latin1'?><a/>",
            Err("/a in the body has a charset that is not read here"),
        ),
        (
            exact,
            ty("text/plain; format=flowed; charset=utf-8"),
            "e",
            Ok("\"e\""),
        ),
        (
            text(),
            ty("text/plain, text/html"),
            "e",
            Err("/a in the body has a Content-Type that is no media type"),
        ),
        (
            text(),
            ty("text/*"),
            "e",
            Err("/a in the body has a Content-Type that is no media type"),
        ),
        (
            text(),
            ty("text/plain; charset=utf-8; charset=utf-8"),
            "e",
            Err("/a in the body has a Content-Type that is no media type"),
        ),
        (
            json_text(),
            ty("application/json"),
            "[1.0, 1e2]",
            Ok("[1.0, 1e2]"),
        ),
        (json_text(), ty("application/problem+json"), "1", Err(media)),
        (
            of(json_text(), &["application/*+json"]),
            ty("application/problem+json"),
            "1",
            Ok("1"),
        ),
        (
            of(json_text(), &["application/*+json"]),
            ty("application/json"),
            "1",
            Err(media),
        ),
        // Neither of these is a range.
        (
            of(json_text(), &["application/*json"]),
            ty("application/json"),
            "1",
            Err(media),
        ),
        (
            of(json_text(), &["*/json"]),
            ty("application/json"),
            "1",
            Err(media),
        ),
        (octets(), ty("application/octet-stream"), "", Ok("\"\"")),
        // The identity codings change nothing (RFC 2045 section 6.2).
        (text(), coding("7BIT"), "e", Ok("\"e\"")),
        (text(), coding("binary"), "e", Ok("\"e\"")),
        (text(), coding("base64"), "ZQ==", Err(transfer)),
        (text(), coding("quoted-printable"), "=65", Err(transfer)),
        (
            of(encoded("base64"), &["text/plain"]),
            coding("Base64"),
            "ZQ==",
            Ok("\"ZQ==\""),
        ),
        // Without the header nobody says whether this is encoded text or four octets.
        (
            of(encoded("base64"), &["text/plain"]),
            String::new(),
            "ZQ==",
            Err(transfer),
        ),
        (
            of(encoded("base64"), &["text/plain"]),
            coding("base32"),
            "ZQ==",
            Err(transfer),
        ),
        // RFC 7578 section 4.8: other fields are ignored.
        (
            text(),
            "\r\nX-Other: 1\r\nX-Other: 2".into(),
            "e",
            Ok("\"e\""),
        ),
    ] {
        let parts = named(vec![("a", Member::One(item))]);
        let read = value(FORM, &form(&[("a", &more, content)]), &parts);
        let expected = expected
            .map(|it| format!("{{\"a\":{it}}}"))
            .map_err(str::to_owned);
        assert_eq!(read, expected, "{more} {content}");
    }
    let parts = named(vec![("a", Member::One(text())), ("n", list(number()))]);
    for (body, why) in [
        (
            form(&[("a", "", "1"), ("a", "", "1")]),
            "/a in the body is there twice",
        ),
        (
            form(&[("n", "", "1"), ("n", "", "secret")]),
            "/n/1 in the body is no number",
        ),
        (
            form(&[("a", "", "1"), ("secret", "", "1")]),
            "the body has a field that is not described",
        ),
    ] {
        assert_eq!(value(FORM, &body, &parts).unwrap_err(), why);
    }
}

#[test]
fn the_field_charset_speaks_for_the_text_parts_without_one() {
    let parts = named(vec![
        ("_charset_", Member::One(text())),
        ("a", Member::One(of(text(), &["text/plain"]))),
    ]);
    let utf8 = "\r\nContent-Type: text/plain; charset=utf-8";
    for (charset, more, content, expected) in [
        ("UTF-8", "", "é", Ok(())),
        ("us-ascii", "", "e", Ok(())),
        ("US-ASCII", utf8, "é", Ok(())),
        (
            "us-ascii",
            "",
            "é",
            Err("/a in the body is not text in its charset"),
        ),
        (
            "us-ascii",
            "; filename=\"é\"",
            "e",
            Err("the body has a file name that is not text in its _charset_"),
        ),
        (
            "iso-8859-1",
            "",
            "e",
            Err("the body has a _charset_ that is not read here"),
        ),
    ] {
        // It speaks for the parts before it too.
        for order in [[0, 1], [1, 0]] {
            let both = [("_charset_", "", charset), ("a", more, content)];
            let read = value(FORM, &form(&order.map(|at| both[at])), &parts);
            assert_eq!(
                read.map(|_| ()),
                expected.map_err(str::to_owned),
                "{charset}"
            );
        }
    }
    // Of the plain text alone (RFC 7578 section 4.6).
    let parts = named(vec![
        ("_charset_", Member::One(text())),
        ("a", Member::One(of(text(), &["text/csv"]))),
    ]);
    let body = form(&[
        ("_charset_", "", "us-ascii"),
        ("a", "\r\nContent-Type: text/csv", "é"),
    ]);
    assert!(value(FORM, &body, &parts).is_ok());
    // Outside a form, RFC 2046 section 4.1.2 makes US-ASCII the default.
    let body = "--B\r\nContent-Type: text/plain\r\n\r\né\r\n--B--";
    assert_eq!(
        value(MIXED, body.as_bytes(), &every(text())).unwrap_err(),
        "/0 in the body is not text in its charset"
    );
}

#[test]
fn nested_parts_have_their_own_boundary_and_places() {
    let outer = named(vec![(
        "f",
        list(nested(every(headed(text(), &["X-Kind"])))),
    )]);
    let wire = |inner: &str| {
        format!(
            "--B\r\nContent-Disposition: form-data; name=\"f\"\r\nContent-Type: multipart/mixed; boundary={inner}\r\n\r\n\
                 --{inner}\r\nx-kind: a \r\n\r\none\r\n--{inner}\r\n\r\ntwo\r\n--{inner}--\r\n--B--"
        )
    };
    let read = read_as(FORM, wire("I").as_bytes(), &outer).unwrap();
    assert_eq!(read.value.text(), r#"{"f":[["one","two"]]}"#);
    let all: Vec<_> = read
        .parts
        .iter()
        .map(|it| (&*it.at, it.headers.len()))
        .collect();
    assert_eq!(all, [("/f/0", 0), ("/f/0/0", 1), ("/f/0/1", 0)]);
    assert_eq!(
        read.parts[1].headers,
        [("X-Kind".to_owned(), "a".to_owned())]
    );
    // RFC 2046 section 5.1.1: the outer boundary may begin no line inside.
    assert_eq!(
        value(FORM, wire("BB").as_bytes(), &outer).unwrap_err(),
        "the body has a line that begins with the boundary and goes on otherwise"
    );
    let whole = wire("I");
    let cut = whole.replace("--I--\r\n", "");
    assert_eq!(
        value(FORM, cut.as_bytes(), &outer).unwrap_err(),
        "/f/0 in the body ends without its last boundary"
    );
    let unmarked = whole.replace("; boundary=I", "");
    assert_eq!(
        value(FORM, unmarked.as_bytes(), &outer).unwrap_err(),
        "/f/0 in the body needs a multipart type as described, with one boundary"
    );
}

#[tokio::test]
async fn what_our_adapter_writes_is_read_back_in_both_editions() {
    let content = json!({
        "schema": {"type": "object", "properties": {
            "text": {"type": "string"}, "n": {"type": "number"},
            "tags": {"type": "array", "items": {"type": "string"}},
            "meta": {"type": "object"},
            "files": {"type": "array", "items": {"contentMediaType": "application/octet-stream"}},
            "photo": {"type": "string"},
            "code": {"type": "string", "contentEncoding": "base64"},
            "pairs": {"type": "object", "properties": {"x": {"type": "string"}, "y": {"type": "string"}}}
        }},
        "encoding": {"photo": {"contentType": "image/png, image/jpeg"}, "pairs": {"style": "form", "explode": false}}
    });
    let pairs = ["x", "y"]
        .map(|name| (name.to_owned(), Scalar::String))
        .into();
    let parts = named(vec![
        ("text", Member::One(text())),
        ("n", Member::One(number())),
        ("tags", list(text())),
        ("meta", Member::One(json_text())),
        ("files", list(octets())),
        (
            "photo",
            Member::One(of(octets(), &["image/png", "image/jpeg"])),
        ),
        ("code", Member::One(encoded("base64"))),
        (
            "pairs",
            Member::One(Content::Joined(',', Joined::Object(pairs)).into()),
        ),
    ]);
    let hostile = "\r\n--openapi-boundary-0000000000000000\r\n--\r\n";
    for edition in EDITIONS {
        for (body, names) in [
            (json!({"text": ""}), json!({})),
            (
                json!({"text": "a\nb\r\nc\rd\r\n", "tags": ["", "é", "--"], "n": 1.5}),
                json!({}),
            ),
            (
                json!({"text": hostile, "meta": {"a": [null, hostile]}}),
                json!({}),
            ),
            (
                json!({"files": ["", "AP8NCg==", "LS0="], "photo": "/w=="}),
                json!({"files": ["é \\\"1\\\".bin", null, ""]}),
            ),
            (
                json!({"code": "AP8=", "pairs": {"x": "a b&=", "y": ""}}),
                json!({}),
            ),
        ] {
            let request = json!({"body": body, "filename": names});
            let choice = json!({"partMedia": {"photo": "image/jpeg"}});
            let (media, wire) = sent(
                edition,
                "multipart/form-data",
                content.clone(),
                choice,
                request,
            )
            .await
            .unwrap_or_else(|| panic!("{edition:?} {body}"));
            let read = read_as(&media, &wire, &parts).unwrap();
            assert_eq!(read.value.text(), sorted(&body), "{edition:?}");
            let of = |at: &str| read.parts.iter().find(|it| it.at == at);
            if let Some(names) = names["files"].as_array() {
                for (index, name) in names.iter().enumerate() {
                    let found = of(&format!("/files/{index}")).unwrap().filename.as_deref();
                    assert_eq!(found, name.as_str().or(Some("blob")));
                }
                assert_eq!(of("/photo").unwrap().media.as_deref(), Some("image/jpeg"));
            }
        }
    }
}

#[tokio::test]
async fn positional_parts_with_header_fields_are_read_back() {
    let link = json!({"X-Kind": {"schema": {"type": "string"}}});
    let content = json!({
        "prefixEncoding": [{"contentType": "application/json", "headers": link}, {"contentType": "image/*"}],
        "itemEncoding": {"contentType": "multipart/mixed", "itemEncoding": {"contentType": "text/plain", "headers": link}}
    });
    let parts = Parts::Unnamed(Positions {
        prefix: vec![headed(json_text(), &["X-Kind"]), of(octets(), &["image/*"])],
        rest: Some(nested(every(headed(text(), &["X-Kind"])))),
    });
    let body = json!([null, "AP8=", ["é", ""], ["--B"]]);
    let headers = json!({"/0": {"X-Kind": "first"}, "/2/1": {"X-Kind": "inner, twice"}});
    let request = json!({"body": body, "partHeaders": headers});
    let choice = json!({"partMedia": {"1": "image/png"}});
    let (media, wire) = sent(EDITIONS[1], "multipart/mixed", content, choice, request)
        .await
        .unwrap();
    let read = read_as(&media, &wire, &parts).unwrap();
    assert_eq!(read.value.text(), body.to_string());
    let found: serde_json::Map<String, Value> = (read.parts.iter())
        .filter(|it| !it.headers.is_empty())
        .map(|it| {
            (
                it.at.clone(),
                it.headers
                    .iter()
                    .cloned()
                    .map(|(name, value)| (name, Value::String(value)))
                    .collect(),
            )
        })
        .collect();
    assert_eq!(Value::Object(found), headers);
}

/// Different requests that our adapter writes as the same octets.
#[tokio::test]
async fn these_requests_are_written_alike() {
    let content = |ty: Value| json!({"schema": {"type": "object", "properties": {"v": ty, "w": {"type": "string"}}}});
    let file = json!({"contentMediaType": "application/octet-stream"});
    let texts = json!({"type": "array", "items": {"type": ["string", "null"]}});
    for edition in EDITIONS {
        for (ty, one, other) in [
            (
                file.clone(),
                json!({"body": {"v": "AA=="}}),
                json!({"body": {"v": "AA=="}, "filename": {"v": "blob"}}),
            ),
            (
                texts.clone(),
                json!({"body": {"v": [], "w": "x"}}),
                json!({"body": {"w": "x"}}),
            ),
            (
                texts.clone(),
                json!({"body": {"v": ["a", null]}}),
                json!({"body": {"v": ["a"]}}),
            ),
            (
                json!({"type": ["string", "null"]}),
                json!({"body": {"v": null, "w": "x"}}),
                json!({"body": {"w": "x"}}),
            ),
            (
                json!({"type": ["string", "number"]}),
                json!({"body": {"v": "1"}}),
                json!({"body": {"v": 1}}),
            ),
            (
                json!({"type": ["string", "array"], "items": {"type": "string"}}),
                json!({"body": {"v": "a"}}),
                json!({"body": {"v": ["a"]}}),
            ),
        ] {
            let write = |request: &Value| {
                sent(
                    edition,
                    "multipart/form-data",
                    content(ty.clone()),
                    json!({}),
                    request.clone(),
                )
            };
            let (a, b) = (write(&one).await.unwrap(), write(&other).await.unwrap());
            assert_eq!(a, b, "{edition:?} {one} {other}");
        }
    }
}

#[test]
fn each_limit_ends_the_reading_and_the_last_allowed_size_does_not() {
    let parts = named(vec![
        ("a", list(text())),
        ("o", Member::One(octets())),
        ("f", Member::One(nested(every(text())))),
        ("j", Member::One(json_text())),
        ("g", Member::One(nested(every(json_text())))),
    ]);
    let why = |body: &[u8], set: &dyn Fn(&mut FormLimits)| {
        let mut limits = FormLimits::default();
        set(&mut limits);
        read(FORM, body, &parts, &limits)
            .err()
            .map(|why| why.message)
    };
    let two = form(&[("a", "", "1"), ("a", "", "2")]);
    // The octets are those of the body, however long Base64 makes the value.
    let zeros = "\0".repeat(1000);
    let raw = form(&[("o", "\r\nContent-Type: application/octet-stream", &zeros)]);
    for body in [&two, &raw] {
        let size = body.len();
        assert_eq!(why(body, &|it| it.value.max_bytes = size), None);
        assert_eq!(
            why(body, &|it| it.value.max_bytes = size - 1).unwrap(),
            "the body is larger than this address takes"
        );
    }

    let many = "the body has more parts than this address takes";
    assert_eq!(why(&two, &|it| it.parts = 2), None);
    assert_eq!(why(&two, &|it| it.parts = 1).unwrap(), many);
    let inner = "--I\r\n\r\n1\r\n--I\r\n\r\n2\r\n--I--";
    let inside = form(&[("f", "\r\nContent-Type: multipart/mixed; boundary=I", inner)]);
    assert_eq!(why(&inside, &|it| it.parts = 3), None);
    assert_eq!(why(&inside, &|it| it.parts = 2).unwrap(), many);

    let header = "Content-Disposition: form-data; name=\"a\"".len();
    let long = "the body has a part 0 with larger header fields than this address takes";
    assert_eq!(why(&two, &|it| it.header_bytes = header), None);
    assert_eq!(why(&two, &|it| it.header_bytes = header - 1).unwrap(), long);
    // Also where the blank line never comes.
    let endless = format!("--B\r\n{}\r\n--B--", "X: y\r\n".repeat(5_000));
    assert_eq!(why(endless.as_bytes(), &|_| ()).unwrap(), long);

    // The depth and the nodes are those of the value in a part.
    let json = "\r\nContent-Type: application/json";
    let list = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
    let bodies = |text: &str| {
        let inner = format!("--I{json}\r\n\r\n{text}\r\n--I--");
        let mixed = "\r\nContent-Type: multipart/mixed; boundary=I";
        [form(&[("j", json, text)]), form(&[("g", mixed, &inner)])]
    };
    let default = JsonLimits::default().max_depth;
    for depth in [1, 2, 100, default, 20_000] {
        for (most, more) in bodies(&list(depth)).iter().zip(&bodies(&list(depth + 1))) {
            assert_eq!(why(most, &|it| it.value.max_depth = depth), None, "{depth}");
            let refused = why(more, &|it| it.value.max_depth = depth).unwrap();
            assert!(refused.contains("cannot be read as JSON"), "{refused}");
        }
    }
    for body in bodies("[1,2,3]") {
        assert_eq!(why(&body, &|it| it.value.max_nodes = 4), None);
        assert!(why(&body, &|it| it.value.max_nodes = 3).is_some());
    }
}

#[test]
fn half_of_a_surrogate_pair_in_a_part_is_refused() {
    let parts = named(vec![("j", Member::One(json_text()))]);
    let part = |json| form(&[("j", "\r\nContent-Type: application/json", json)]);
    for json in HALVES {
        assert_eq!(
            value(FORM, &part(json), &parts).unwrap_err(),
            "/j in the body has a text with half of a surrogate pair",
            "{json}"
        );
    }
    for json in WHOLE {
        assert_eq!(
            value(FORM, &part(json), &parts).unwrap(),
            format!(r#"{{"j":{json}}}"#)
        );
    }
}

#[test]
fn hostile_parts_are_read_to_the_end() {
    hostile_parts(|piece, read| read(MIB / piece.len()));
}
#[test]
#[ignore = "compares times, which a busy machine disturbs"]
fn hostile_parts_take_linear_time() {
    hostile_parts(takes_linear_time);
}
/// Gives `check` each kind of hostile body, and the reading of it with this many pieces.
fn hostile_parts(check: impl Fn(&str, &dyn Fn(usize))) {
    let parts = named(vec![("a", list(text()))]);
    let boundary = "-".repeat(70);
    let media = format!("multipart/form-data; boundary={boundary}");
    let limits = FormLimits {
        parts: usize::MAX,
        header_bytes: usize::MAX,
        value: JsonLimits::default(),
    };
    let field = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"a\"");
    let almost = format!("\r\n--{}", "-".repeat(69));
    for (head, piece) in [
        ("", "\r\n"),
        ("", "-"),
        ("", &*almost),
        (&*format!("{field}\r\n\r\n"), &*almost),
        (&*format!("{field}\r\n\r\n"), "\r\n-"),
        (&*format!("{field}\r\n"), "X: y\r\n"),
        (&*format!("{field}\r\n"), "\t\r\n"),
        (&*format!("{field}; filename=\""), "\\"),
        (&*field, ";"),
        (&*field, "; x=y"),
        ("", &*format!("{field}\r\n\r\nx\r\n")),
    ] {
        check(piece, &|count| {
            let body = format!("{head}{}\r\n--{boundary}--", piece.repeat(count));
            let _ = read(&media, body.as_bytes(), &parts, &limits);
        });
    }
    let parts = every(of(text(), &["*/*"]));
    for (head, piece) in [
        ("Content-Transfer-Encoding: base64\r\n\r\n", "="),
        ("Content-Transfer-Encoding: base64\r\n\r\n", "\r\n"),
        ("Content-Transfer-Encoding: quoted-printable\r\n\r\n", "="),
        (
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
            "=\r\n",
        ),
        ("Content-Transfer-Encoding: quoted-printable\r\n\r\n", " "),
        ("Content-Type: text/xml\r\n\r\n<?xml", " encoding"),
        ("Content-Type: text/xml\r\n\r\n<?xml", "?"),
        ("Content-Type: text/css\r\n\r\n@charset \"", "x"),
        ("Content-Type: text/plain; a=/", "; a=/"),
    ] {
        check(piece, &|count| {
            let body = format!("--B\r\n{head}{}\r\n--B--", piece.repeat(count));
            let _ = read(MIXED, body.as_bytes(), &parts, &limits);
        });
    }
}

/// The value of one part without a name, with these header fields.
fn alone(item: Item, fields: &str, content: &[u8]) -> Result<Value, String> {
    let body = [
        b"--B\r\n",
        fields.as_bytes(),
        b"\r\n\r\n",
        content,
        b"\r\n--B--",
    ]
    .concat();
    let text = value(MIXED, &body, &every(of(item, &["*/*"])))?;
    let read: Value = serde_json::from_str(&text).unwrap();
    Ok(read[0].clone())
}

#[test]
fn the_charset_that_is_not_stated_is_the_one_of_the_media_type() {
    let ascii = "/0 in the body is not text in its charset";
    let other = "/0 in the body has a charset that is not read here";
    for (media, content, expected) in [
        // RFC 7303 section 3.2 and XML 1.0 section 4.3.3.
        ("text/xml", "<a>é</a>", Ok(())),
        ("application/xml", "<a>é</a>", Ok(())),
        ("image/svg+xml", "<a>é</a>", Ok(())),
        (
            "text/xml",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><é/>",
            Ok(()),
        ),
        (
            "text/xml",
            "<?xml version='1.0' encoding = 'iso-8859-1' ?><é/>",
            Err(other),
        ),
        (
            "text/xml",
            "<?xml version='1.0' encoding='US-ASCII'?><é/>",
            Err(ascii),
        ),
        (
            "text/xml",
            "<?xml-stylesheet encoding='iso-8859-1'?><é/>",
            Ok(()),
        ),
        // The parameter wins over the declaration, and a byte order mark over both.
        (
            "text/xml; charset=utf-8",
            "<?xml version='1.0' encoding='iso-8859-1'?><é/>",
            Ok(()),
        ),
        ("text/xml; charset=us-ascii", "\u{feff}<é/>", Ok(())),
        ("text/xml; charset=us-ascii", "<é/>", Err(ascii)),
        // CSS Syntax section 3.2.
        ("text/css", "é{}", Ok(())),
        ("text/css", "@charset \"iso-8859-1\";é{}", Err(other)),
        ("text/css", "@charset \"utf-16le\";é{}", Ok(())),
        ("text/css", "@charset 'iso-8859-1';é{}", Ok(())),
        // The HTML Standard, RFC 7111, RFC 9239, RFC 5545 and RFC 6350.
        ("text/html", "é", Ok(())),
        ("text/csv", "é", Ok(())),
        ("text/javascript", "é", Ok(())),
        ("text/calendar", "é", Ok(())),
        ("text/vcard", "é", Ok(())),
        // RFC 6657 section 4 keeps US-ASCII here.
        ("text/plain", "é", Err(ascii)),
        ("text/x-unknown", "é", Err(ascii)),
    ] {
        let read = alone(
            text(),
            &format!("Content-Type: {media}"),
            content.as_bytes(),
        );
        assert_eq!(
            read,
            expected.map(|()| content.into()).map_err(str::to_owned),
            "{media} {content}"
        );
    }
}

#[test]
fn a_transfer_coding_is_undone_outside_a_form() {
    let coded = |coding: &str| format!("Content-Transfer-Encoding: {coding}");
    let bad = "/0 in the body does not follow its Content-Transfer-Encoding";
    for (coding, content, expected) in [
        // RFC 2045 section 6.8: what is not in the alphabet is ignored.
        ("BASE64", "YWJj\r\nw6k=\r\n", Some("abcé")),
        ("base64", "Y-W!J j", Some("abc")),
        ("base64", "", Some("")),
        ("base64", "YWI", None),
        ("base64", "YWI=YWI=", None),
        // RFC 2045 section 6.7.
        ("quoted-printable", "a=3Db =C3=A9", Some("a=b é")),
        (
            "Quoted-Printable",
            "a=\r\nb \t\r\nc=20\r\n",
            Some("ab\r\nc \r\n"),
        ),
        ("quoted-printable", "a= \t\r\nb=", Some("ab")),
        ("quoted-printable", "=c3=a9", Some("é")),
        ("quoted-printable", "a=4", None),
        ("quoted-printable", "a=+4", None),
        ("quoted-printable", "a==", None),
        ("quoted-printable", "a=\nb", None),
        ("quoted-printable", "é", None),
    ] {
        let read = alone(
            text(),
            &format!("{}\r\nContent-Type: text/csv", coded(coding)),
            content.as_bytes(),
        );
        assert_eq!(
            read,
            expected.map(Value::from).ok_or(bad.to_owned()),
            "{coding} {content:?}"
        );
    }
    let octet = "\r\nContent-Type: application/octet-stream";
    let read = alone(octets(), &(coded("base64") + octet), b"/w\r\n==");
    assert_eq!(read.unwrap(), "/w==");
    // Nobody can undo one that is unknown, and RFC 2045 section 6.4 allows none here.
    let other = "/0 in the body has another Content-Transfer-Encoding than its description";
    let message = "\r\nContent-Type: message/rfc822";
    for fields in [coded("x-own"), coded("base64") + message] {
        assert_eq!(alone(text(), &fields, b"YQ==").unwrap_err(), other);
    }
}

#[test]
fn an_extended_name_beside_the_plain_one_is_not_lost() {
    let parts = named(vec![("a", Member::One(text()))]);
    for (more, extended) in [
        // As .NET sends it.
        ("filename=a.txt; filename*=utf-8''a.txt", None),
        ("filename*=UTF-8'en'a%20b; filename=\"a b\"", None),
        ("name*=utf-8''a", None),
        (
            "filename=\"=?utf-8?B?w6kudHh0?=\"; filename*=utf-8''%C3%A9.txt",
            Some("filename*=utf-8''%C3%A9.txt"),
        ),
        (
            "filename=x; filename*=iso-8859-1''x",
            Some("filename*=iso-8859-1''x"),
        ),
        ("filename=x; filename*=x", Some("filename*=x")),
        ("name*=utf-8''b", Some("name*=utf-8''b")),
        (
            "filename=x; filename*0=\"x\"; filename*1=y; size=1",
            Some("filename*0=\"x\"; filename*1=y"),
        ),
    ] {
        let read = read_as(FORM, &form(&[("a", &format!("; {more}"), "x")]), &parts).unwrap();
        assert_eq!(read.parts[0].extended.as_deref(), extended, "{more}");
        assert_eq!(
            read.parts[0].filename.is_some(),
            more.contains("filename="),
            "{more}"
        );
    }
}

#[test]
fn a_digest_holds_messages() {
    let (message, body) = ("message/rfc822", "--B\r\n\r\nSubject: é\r\n\r\nx\r\n--B--");
    let digest = "multipart/digest; boundary=B";
    let messages = every(of(text(), &[message]));
    assert_eq!(
        value(digest, body.as_bytes(), &messages).unwrap(),
        r#"["Subject: é\r\n\r\nx"]"#
    );
    assert!(value(MIXED, body.as_bytes(), &messages).is_err());
    assert!(value(digest, body.as_bytes(), &every(text())).is_err());
}

/// RFC 7578 section 4.8 has them ignored, however often they are there.
#[test]
fn header_fields_of_a_forms_part_are_ignored() {
    let parts = named(vec![("a", Member::One(headed(text(), &["X-Part"])))]);
    let read = read_as(
        FORM,
        &form(&[("a", "\r\nX-Part: 1\r\nX-Part: 2", "x")]),
        &parts,
    )
    .unwrap();
    assert_eq!(read.parts[0].headers, []);
}

/// OpenAPI's example has `type=text/html` without the quotation marks of RFC 2045.
#[test]
fn a_slash_in_a_parameter_needs_no_quotation_marks() {
    let html =
        media_type(" multipart/related; type=text/html ;start=\"a\\\"b\"; boundary=B").unwrap();
    assert_eq!(html.parameter("type"), Some("text/html"));
    assert_eq!(html.parameter("start"), Some("a\"b"));
    assert_eq!(boundary(&html), Some("B"));
    for bad in [
        "a/b; type=a b",
        "a/b; type=a=b",
        "a/b; a/b=c",
        "a/b; type=",
        "a/b; type=\"a",
        "a/b/c; type=a/b",
    ] {
        assert_eq!(media_type(bad), None, "{bad}");
    }
}
