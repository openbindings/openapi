//! Expressions and values meant to run away or to be very large. Each stops at one of the
//! crate's limits, and the next call answers with exact numbers.
//!
//! The evaluation stack is a second barrier that no test here reaches: endless recursion
//! stops at the evaluator's own depth limit first, however large that stack is.
use openbindings::{JsonLimits, JsonValue};
use openbindings_jsonata::{Error, Limit, check, evaluate};

/// What `expression` makes of `root`, as JSON text.
fn over(expression: &str, root: Option<&JsonValue>) -> Result<Option<String>, Error> {
    evaluate(expression, root, &[]).map(|v| v.map(|v| v.text().into_owned()))
}

/// Each expression stops at a limit in `limits`, and the call after it is unaffected.
fn stops(limits: &[Limit], expressions: &[&str], root: Option<&JsonValue>) {
    for expression in expressions {
        let shown: String = expression.chars().take(80).collect();
        match over(expression, root) {
            Err(Error::Limit(limit)) if limits.contains(&limit) => {}
            other => panic!("{shown}: {:?}", other.map(|v| v.map(|v| v.len()))),
        }
        numbers_cross_exactly(&shown);
    }
}

/// Numbers binary64 cannot hold go in and come out as written, and none is computed with.
fn numbers_cross_exactly(after: &str) {
    let text = "[9007199254740993,-9007199254740993,1152921504606846977,0.1234567890123456789]";
    let root = JsonValue::parse(text).unwrap();
    for expression in ["$", "$map($, function($n){$n})"] {
        let copied = over(expression, Some(&root)).unwrap().unwrap();
        assert_eq!(copied, text, "{expression} after {after}");
    }
    let sum = over("$[0] + 1", Some(&root));
    assert_eq!(sum, Err(Error::Failed), "after {after}");
}

#[test]
fn unbounded_recursion_stops() {
    stops(
        &[Limit::Depth],
        &[
            "($f := function($n){1 + $f($n + 1)}; $f(0))",
            "($a := function($n){1 + $b($n)}; $b := function($n){1 + $a($n)}; $a(0))",
        ],
        None,
    );
}

#[test]
fn unbounded_loops_stop() {
    stops(
        &[Limit::Work],
        &[
            "($f := function($n){$f($n + 1)}; $f(0))",
            "($a := function($n){$b($n)}; $b := function($n){$a($n)}; $a(0))",
            "(function($x){$x($x)})(function($x){$x($x)})",
            "$map([1..5000], function($i){$map([1..5000], function($j){$i * $j})})",
        ],
        None,
    );
}

/// Some reach the steps before the memory. Which one is not promised.
#[test]
fn very_large_strings_and_arrays_stop() {
    stops(
        &[Limit::Memory, Limit::Work],
        &[
            "($d := function($s){$d($s & $s)}; $d('a'))",
            "($d := function($a){$d($append($a, $a))}; $d([1]))",
            "$pad('', 9000000, 'a')",
            "$replace($pad('', 100000, 'a'), 'a', $pad('', 100000, 'b'))",
            "[1..10000000]",
            "$count([1..3000].([1..3000]))",
            // A long text read again and again costs its length each time.
            "($s := $pad('', 1000000, 'a'); $f := function($n){($contains($s, 'b'); $f($n + 1))}; $f(0))",
            "($s := $pad('', 1000000, 'a'); $f := function($n){($x := $s & 'b'; $f($n + 1))}; $f(0))",
        ],
        None,
    );
}

#[test]
fn catastrophic_regular_expressions_stop() {
    stops(
        &[Limit::Work, Limit::Memory],
        &[
            "$contains($pad('', 40, 'a') & '!', /^(a+)+$/)",
            "$contains($pad('', 40, 'a') & '!', /^(a|a)*$/)",
            "$contains($pad('', 60, 'a'), /^(.*a){20}b$/)",
            "$contains($pad('', 20000, 'x'), /.*.*=.*/)",
            "$replace($pad('', 100000, 'a'), /a/, 'bb')",
        ],
        None,
    );
}

#[test]
fn a_hostile_text_stops_when_it_is_checked() {
    let deep = "(".repeat(100_000) + "1" + &")".repeat(100_000);
    assert!(matches!(check(&deep), Err(Error::Limit(_))));
    numbers_cross_exactly("a deep expression");
    let long = " ".repeat(7_000_000) + "1";
    assert_eq!(check(&long), Err(Error::Limit(Limit::Memory)));
    numbers_cross_exactly("a long expression");
}

#[test]
fn hostile_values_stop_even_where_nothing_reads_them() {
    let mut limits = JsonLimits::default();
    (limits.max_bytes, limits.max_nodes) = (usize::MAX, usize::MAX);
    let value = |text: String| JsonValue::parse_with_limits(text, limits).unwrap();
    let wide = value(format!("[{}1]", "1,".repeat(3_000_000)));
    stops(&[Limit::Work, Limit::Memory], &["$", "1"], Some(&wide));
    let deep = value("[".repeat(200) + &"]".repeat(200));
    stops(&[Limit::Depth], &["$", "1"], Some(&deep));
}

/// The README's own example of the steps a call may take, from both sides.
#[test]
fn the_steps_are_the_documented_ones() {
    let record = r#"{"id":1000,"name":"user-0","email":"user0@example.com","active":true,"score":12.5,"tags":["a","b"]}"#;
    let list = |n| format!("[{}]", vec![record; n].join(","));
    let copy = |text: &str| over("$", Some(&JsonValue::parse(text).unwrap()));
    let within = list(1_600);
    assert_eq!(copy(&within), Ok(Some(within)));
    assert_eq!(copy(&list(1_700)), Err(Error::Limit(Limit::Work)));
}

/// The evaluator may decline a value that holds a number and the binary64 number it rounds
/// to. It never gives one for the other.
#[test]
fn a_number_is_never_exchanged_for_the_one_it_rounds_to() {
    for text in [
        "[9007199254740993,9007199254740992]",
        "[9007199254740992,9007199254740993]",
        "[0.1,0.10000000000000000001]",
    ] {
        let root = JsonValue::parse(text).unwrap();
        match over("$", Some(&root)) {
            Ok(Some(copied)) => assert_eq!(copied, text),
            Err(Error::Declined(_)) => {}
            other => panic!("{text}: {other:?}"),
        }
        // Each is copied exactly by itself.
        for (at, item) in root.view().elements().unwrap().enumerate() {
            let copied = over(&format!("$[{at}]"), Some(&root));
            assert_eq!(
                copied,
                Ok(Some(item.to_owned().text().into_owned())),
                "{text}"
            );
        }
    }
}
