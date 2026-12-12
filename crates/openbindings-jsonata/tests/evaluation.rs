use openbindings::JsonValue;
use openbindings_jsonata::{Error, Limit, check, evaluate};

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
/// The result over a root value, as JSON text.
fn over(expression: &str, root: &str) -> Result<Option<String>, Error> {
    evaluate(expression, Some(&json(root)), &[]).map(|v| v.map(|v| v.text().to_owned()))
}
fn alone(expression: &str) -> Result<Option<String>, Error> {
    evaluate(expression, None, &[]).map(|v| v.map(|v| v.text().to_owned()))
}

#[test]
fn the_module_is_the_recorded_one() {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(include_bytes!("../src/guest.wasm"));
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        hex,
        "1280308cfe2c53950c33abccaa96906375f38635de13ad4479dcda69a843d6b7"
    );
}

#[test]
fn a_root_value_is_optional_and_null_is_a_value() {
    assert_eq!(over("$", "null").unwrap().as_deref(), Some("null"));
    assert_eq!(alone("$").unwrap(), None);
    assert_eq!(over("missing", "{}").unwrap(), None);
    assert_eq!(over("n * 7", r#"{"n": 6}"#).unwrap().as_deref(), Some("42"));
}

#[test]
fn variables_are_seen_by_name_and_only_where_given() {
    let (status, headers) = (json("404"), json(r#"{"etag": "\"é\""}"#));
    let seen = evaluate(
        "[$status, $headers.etag, $exists($)]",
        None,
        &[("status", &status), ("headers", &headers)],
    );
    assert_eq!(seen.unwrap().unwrap().text(), r#"[404,"\"é\"",false]"#);
    assert_eq!(
        alone("[$exists($status), $exists($headers)]").unwrap(),
        Some("[false,false]".into())
    );
    assert!(matches!(
        evaluate("$other", None, &[("other", &status)]),
        Err(Error::Declined(_))
    ));
}

#[test]
fn a_copied_number_keeps_its_exact_value() {
    let copy = |number| over("{\"n\": n}", &format!(r#"{{"n": {number}, "other": 1}}"#));
    for number in [
        "9007199254740992",
        "0.1",
        "1e-323",
        "9007199254740993",
        "0.1234567890123456789",
    ] {
        let copied = json(&copy(number).unwrap().unwrap());
        let copied = copied.get("n").unwrap().to_owned();
        assert_eq!(copied.semantic_eq(&json(number)), Some(true), "{number}");
    }
    // A number the expression does not read does not matter.
    let beside = r#"{"n": 1, "other": 9007199254740993}"#;
    assert_eq!(over("n", beside).unwrap().as_deref(), Some("1"));
}

#[test]
fn an_integer_binary64_cannot_hold_fails_where_it_is_computed() {
    let big = r#"{"n": 9007199254740993}"#;
    for expression in ["n + 0", "'u-' & n", "n > 1", "$string(n)", "$sort([n, 1])"] {
        assert_eq!(over(expression, big), Err(Error::Failed), "{expression}");
    }
    // The kind fails this comparison; the evaluator, unable to tell how the number is
    // read, declines it, which also gives no result.
    assert!(matches!(over("n = 1", big), Err(Error::Declined(_))));
    // An integer binary64 holds is computed and written as binary64.
    assert_eq!(
        over("n + 0", r#"{"n": 1152921504606846976}"#)
            .unwrap()
            .as_deref(),
        Some("1152921504606847000")
    );
}

#[test]
fn a_check_reads_every_branch_and_runs_none() {
    assert_eq!(check("$error('not run')"), Ok(()));
    assert_eq!(check("false ? (1 +) : 2"), Err(Error::Syntax));
    assert_eq!(check(""), Err(Error::Syntax));
    assert_eq!(check("$undefinedFunction(1)"), Ok(()));
}

#[test]
fn a_failed_evaluation_holds_no_value() {
    assert_eq!(
        over("$error(secret)", r#"{"secret": "x"}"#),
        Err(Error::Failed)
    );
    assert_eq!(alone("$undefinedFunction(1)"), Err(Error::Failed));
    assert_eq!(alone("[$sum]"), Err(Error::Failed));
    assert_eq!(alone("1/0"), Err(Error::Failed));
}

#[test]
fn each_limit_is_named() {
    assert_eq!(
        alone("($down := function($n){$n = 0 ? 0 : $down($n - 1)}; $down(10000000))"),
        Err(Error::Limit(Limit::Work))
    );
    let nested = "[".repeat(200) + &"]".repeat(200);
    assert_eq!(over("1", &nested), Err(Error::Limit(Limit::Depth)));
    let large = format!("\"{}\"", "a".repeat(7_000_000));
    assert_eq!(over("1", &large), Err(Error::Limit(Limit::Memory)));
}

#[test]
fn a_clock_is_read_where_there_is_one() {
    let now = alone("$millis()").unwrap().unwrap();
    assert!(now.parse::<u64>().unwrap() > 1_700_000_000_000);
}
