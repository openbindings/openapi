use openbindings::JsonValue;
use openbindings_jsonata::{Error, Limit, check, evaluate, evaluate_with_json};

fn json(text: &str) -> JsonValue {
    JsonValue::parse(text).unwrap()
}
/// The result over a root value, as JSON text.
fn over(expression: &str, root: &str) -> Result<Option<String>, Error> {
    evaluate(expression, Some(&json(root)), &[]).map(|v| v.map(|v| v.text().into_owned()))
}
fn alone(expression: &str) -> Result<Option<String>, Error> {
    evaluate(expression, None, &[]).map(|v| v.map(|v| v.text().into_owned()))
}

#[test]
fn the_module_is_the_recorded_one() {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(include_bytes!("../src/guest.wasm"));
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        hex,
        "4208aa785b0ef9c9144ca055f5d120dffead3178e42bc2d6250f6e29a442a502"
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
fn a_call_after_each_kind_of_fault_is_unaffected() {
    let big = r#"{"n": 9007199254740993}"#;
    let after = |fault: &str| {
        let status = JsonValue::string(fault).unwrap();
        let copied = evaluate(
            r#"{"n": n, "status": $status}"#,
            Some(&json(big)),
            &[("status", &status)],
        )
        .map(|v| v.map(|v| v.text().into_owned()));
        let expected = format!(r#"{{"n":9007199254740993,"status":"{fault}"}}"#);
        assert_eq!(copied, Ok(Some(expected)), "after {fault}");
    };
    assert_eq!(check(""), Err(Error::Syntax));
    after("syntax");
    assert_eq!(alone("1/0"), Err(Error::Failed));
    after("failure");
    assert_eq!(
        over("n = 1", big),
        Err(Error::Declined(
            "it cannot tell whether a number it reads is copied or computed"
        ))
    );
    after("refusal");
    let nested = "[".repeat(200) + &"]".repeat(200);
    assert_eq!(over("1", &nested), Err(Error::Limit(Limit::Depth)));
    after("depth");
    // Doubling a text 23 times needs more memory than an instance has.
    let doubled = "($d := function($s, $n){$n = 0 ? $s : $d($s & $s, $n - 1)}; $d('a', 23))";
    assert_eq!(alone(doubled), Err(Error::Limit(Limit::Memory)));
    after("memory");
    assert_eq!(
        alone("($down := function($n){$n = 0 ? 0 : $down($n - 1)}; $down(10000000))"),
        Err(Error::Limit(Limit::Work))
    );
    after("work");
}

#[test]
fn a_clock_is_read_where_there_is_one() {
    let now = alone("$millis()").unwrap().unwrap();
    assert!(now.parse::<u64>().unwrap() > 1_700_000_000_000);
}

#[test]
fn incompatible_forms_decline_during_check_even_before_a_response() {
    for expr in [
        "[$count(?)(1)]",
        "[$string(?)(1)]",
        "[$sum(?)(1)]",
        r#"$eval("$contains('abc', /b/u)")"#,
        r"$contains('uu041', /^\u+041$/)",
    ] {
        assert!(matches!(check(expr), Err(Error::Declined(_))), "{expr}");
        assert!(matches!(alone(expr), Err(Error::Declined(_))), "{expr}");
    }
    assert_eq!(
        alone("'$eval $round(?)'").unwrap().unwrap(),
        r#""$eval $round(?)""#
    );
}

#[test]
fn divergent_intermediate_numbers_do_not_turn_into_successful_results() {
    for expr in [
        "$max([1,$number('120o7'),3])",
        "$min([1,$number('120o7'),3])",
        "$number('0x' & $pad('',300,'F')) > 1",
        "$average([1e308,1e308])",
        "$round(1,400)",
        "$formatNumber(1e21,'0')",
        "$formatNumber(1152921504606846976,'#')",
    ] {
        assert_eq!(check(expr), Ok(()), "{expr}");
        assert!(matches!(alone(expr), Err(Error::Declined(_))), "{expr}");
    }
    assert!(matches!(
        over("$average(values)", r#"{"values":[1e308,1e308]}"#),
        Err(Error::Declined(_))
    ));
    assert_eq!(
        alone("[$average([1,2,3]),$round(1.23,1),$number('0xff'),$formatNumber(42,'00')]")
            .unwrap()
            .unwrap(),
        r#"[2,1.2,255,"42"]"#
    );
    assert_eq!(
        over("$number(n)", r#"{"n":9007199254740993}"#)
            .unwrap()
            .unwrap(),
        "9007199254740993"
    );
}

#[test]
fn text_conversion_checks_do_not_change_exact_copies() {
    let root = r#"{"v":944197078768878.5}"#;
    for expr in ["$string(v)", "'' & v"] {
        assert_eq!(check(expr), Ok(()));
        assert_eq!(
            over(expr, root).unwrap().as_deref(),
            Some(r#""944197078768879""#)
        );
    }
    assert_eq!(over("v", root).unwrap().unwrap(), "944197078768878.5");
    assert_eq!(
        alone("$string(944197078768879.5)").unwrap().unwrap(),
        r#""944197078768880""#
    );
    assert!(matches!(
        alone("$contains('😀',/^.$/)"),
        Err(Error::Declined(_))
    ));
    assert!(matches!(
        over("$split(s,'')", r#"{"s":"😀ab"}"#),
        Err(Error::Declined(_))
    ));
    assert_eq!(
        alone("$merge([{'b':1},{'1':3}])~>$keys()")
            .unwrap()
            .as_deref(),
        Some(r#"["1","b"]"#)
    );
    assert_eq!(
        over("a#$i.[n,$i]", r#"{"a":[{"n":3},{"n":5}]}"#)
            .unwrap()
            .as_deref(),
        Some("[3,0,5,1]")
    );
    assert_eq!(
        alone("$fromMillis(0,'[H01]:[m01][Z]','-0930')")
            .unwrap()
            .as_deref(),
        Some(r#""13:30-10:30""#)
    );
    assert_eq!(alone("(function($x){$x})(?)(42)").unwrap().unwrap(), "42");
}

#[test]
fn release_guest_recovers_answers_and_preserves_an_explicit_refusal() {
    assert_eq!(
        alone("$type($parseInteger('none','0'))")
            .unwrap()
            .as_deref(),
        Some(r#""object""#)
    );
    assert_eq!(
        alone("$toMillis('0001-01-01Z')").unwrap().as_deref(),
        Some("978307200000")
    );
    let shared = "($x:=1;$read:=function(){$x};[$x:=2,$read()][1])";
    assert_eq!(check(shared), Ok(()));
    assert!(matches!(alone(shared), Err(Error::Declined(_))));
    assert_eq!(
        alone("[$x:=2,false ? $x : 1]").unwrap().as_deref(),
        Some("[2,1]")
    );
}

#[test]
fn explicit_callable_arguments_keep_their_wrapper_in_tail_position() {
    let wrapped = alone("$replace('abc','b',$string)").unwrap().unwrap();
    assert!(wrapped.starts_with(r#""aasync function"#));
    for expr in [
        "(function(){$replace('abc','b',$distinct($string))})()",
        "($f:=function(){1};(function(){$replace('abc','b',$distinct($f))})())",
    ] {
        assert_eq!(alone(expr).unwrap(), Some(wrapped.clone()));
    }
    assert_eq!(
        alone("(function(){$replace('abc','b',$string)})()")
            .unwrap()
            .as_deref(),
        Some(r#""a[object Object]c""#)
    );
}

#[test]
fn each_explicit_callable_argument_has_a_fresh_identity() {
    for expr in [
        "(function($f){ [(function($g){ $g = $f })($f)] })(function(){1})[0]",
        "($f:=function(){1};$distinct($f)=$f)",
        "($f:=function(){1};$distinct($f)=$distinct($f))",
    ] {
        assert_eq!(alone(expr).unwrap().as_deref(), Some("false"));
    }
    assert_eq!(
        alone("($f:=$distinct($string);$f=$f)").unwrap().as_deref(),
        Some("true")
    );
}

#[test]
fn a_transform_checks_its_own_clone_binding_at_runtime() {
    for expr in [
        "($clone:=function($o){{'c':1}};{'a':1} ~> |$|{'b':2}|)",
        "(function($clone){{'a':1} ~> |$|{'b':2}|})(function($o){{'c':1}})",
    ] {
        assert_eq!(check(expr), Ok(()));
        assert_eq!(alone(expr).unwrap().as_deref(), Some(r#"{"c":1,"b":2}"#));
    }
    for expr in [
        "($o:={'a':1};$clone:=function($v){$v};$o ~> |$|{'b':2}|)",
        "($clone:=function($v){{'a':{'n':1}}};{'n':1} ~> |a|{'x':2}|)",
        "[{'a':1} ~> |$|{'b':2}|,$clone:=function($o){{'c':1}}][0]",
    ] {
        assert!(matches!(alone(expr), Err(Error::Declined(_))));
    }
    assert_eq!(
        alone("((function($clone){1})(2);{'a':1} ~> |$|{'b':2}|)")
            .unwrap()
            .as_deref(),
        Some(r#"{"a":1,"b":2}"#)
    );
}

#[test]
fn direct_regex_calls_see_missing_fields_after_a_custom_copy() {
    let expr = "($clone:=function($x){{'c':1}}; {'s':'b'} ~> |$|{'r':($r:=/b*/;$r(s).start),'groups':($r:=/(a)?([^a]+)/;$r(s).groups)}|)";
    assert_eq!(
        alone(expr).unwrap().as_deref(),
        Some(r#"{"c":1,"r":0,"groups":[null,"undefined"]}"#)
    );
    assert!(matches!(
        alone("($r:=/e/;$r(missing).next())"),
        Err(Error::Declined(_))
    ));
}

#[test]
fn direct_regex_calls_keep_numeric_subjects() {
    for expr in ["/,2/([1,2,3]).start", "/2/(12).start"] {
        assert_eq!(alone(expr).unwrap().as_deref(), Some("1"));
    }
    assert_eq!(alone("$map([1,2],/a/)").unwrap(), None);
}

#[test]
fn invalid_millis_remain_explicit_declines() {
    for expr in [
        "$fromMillis($toMillis('2024-13'))",
        "$fromMillis($parseInteger('x','0'))",
    ] {
        assert!(matches!(alone(expr), Err(Error::Declined(_))));
    }
}

#[test]
fn regex_cursor_is_shared_only_by_aliases_and_continuations() {
    for (expr, expected) in [
        (
            "($r:=/a/;$m:=$r('aaa');$r('zzzz');$m.next().start)",
            Some("0"),
        ),
        ("($r:=/a/;$m:=$r('aaa');$r('xxxa');$m.next().start)", None),
        (
            "($r:=/a/;$m:=$r('aaa');$contains('zzz',$r);$m.next().start)",
            Some("0"),
        ),
        (
            "($r:=/a/;$m:=$r('aaa');$m.next();$m.next().start)",
            Some("2"),
        ),
        (
            "($r:=/a/;$m:=$r('aaa');/a/('zzzz');$m.next().start)",
            Some("1"),
        ),
        (
            "($r:=/a/;$m:=$r('aaaa');$s:=$r;$split('éa',$s);$m.next().start)",
            Some("2"),
        ),
    ] {
        assert_eq!(alone(expr).unwrap().as_deref(), expected, "{expr}");
    }
    assert!(matches!(
        alone("($r:=/a/;$m:=$r('aaa');[$r('zzz').start,$m.next().start])"),
        Err(Error::Declined(_))
    ));
}

#[test]
fn regex_offsets_distinguish_the_end_from_past_it() {
    for (expr, expected) in [
        ("/b*/('ab',10).start", None),
        ("/a/('aa',true).start", Some("1")),
        ("/a/('aa','1').start", Some("1")),
        ("/a/('aa',1).start", Some("1")),
        ("/b*/('ab',2).start", Some("2")),
        ("/b*/('é汉',3).start", None),
    ] {
        assert_eq!(alone(expr).unwrap().as_deref(), expected, "{expr}");
    }
    assert!(matches!(
        alone("/a/('aaa',[1]).start"),
        Err(Error::Declined(_))
    ));
}

#[test]
fn a_string_split_wraps_its_limit_but_a_regex_split_does_not() {
    assert_eq!(
        alone(r#"$split("a,b", ",", 4294967296)"#)
            .unwrap()
            .as_deref(),
        Some("[]")
    );
    assert_eq!(
        alone(r#"$split("a,b", /,/, 4294967296)"#)
            .unwrap()
            .as_deref(),
        Some(r#"["a","b"]"#)
    );
}

#[test]
fn a_capture_uses_the_decimal_prefix_of_its_replacement_window() {
    let expression = r#"$replace("ab", /(a)(b)()()()()()()()()/, "[$ 1]")"#;
    assert_eq!(alone(expression).unwrap().as_deref(), Some(r#""[a1]""#));
}

#[test]
fn date_offsets_and_picture_widths_follow_radix_inference() {
    assert_eq!(
        alone(r#"$fromMillis(0,"[H01]:[m01]","0x10")"#)
            .unwrap()
            .as_deref(),
        Some(r#""00:16""#)
    );
    assert_eq!(
        alone(r#"$fromMillis(0,"[H,0x4]")"#).unwrap().as_deref(),
        Some(r#""0000""#)
    );
}

#[test]
fn the_whole_input_is_itself_wherever_it_is_placed() {
    let placed = "{\"body\": {\"value\": $$}}";
    for value in [
        "[]", "[1]", "[null]", "[[1]]", "[[]]", "[1,2]", "null", "{}", "\"\"",
    ] {
        assert_eq!(
            over(placed, value).unwrap(),
            Some(format!(r#"{{"body":{{"value":{value}}}}}"#))
        );
    }
    // Absent input leaves the member out, which null does not.
    assert_eq!(alone(placed).unwrap().as_deref(), Some(r#"{"body":{}}"#));
    assert_eq!(
        over("{\"a\": {\"n\": $count($$)}}", "[]")
            .unwrap()
            .as_deref(),
        Some(r#"{"a":{"n":0}}"#)
    );
    // In a nested constructor `$` is each item in turn, as in JSONata.
    assert_eq!(
        over("{\"body\": {\"value\": $}}", "[1]")
            .unwrap()
            .as_deref(),
        Some(r#"{"body":{"value":1}}"#)
    );
}

#[test]
fn an_array_constructor_takes_the_items_of_the_whole_input() {
    for value in ["[]", "[1]", "[null]", "[[1]]", "[[]]", "[1,2]"] {
        assert_eq!(
            over("{\"body\": [$$], \"in\": {\"v\": [$$]}}", value).unwrap(),
            Some(format!(r#"{{"body":{value},"in":{{"v":{value}}}}}"#))
        );
    }
    // `[[$$]]` holds the array itself.
    assert_eq!(over("[[$$]]", "[]").unwrap().as_deref(), Some("[[]]"));
    assert_eq!(over("[[$$]]", "[1]").unwrap().as_deref(), Some("[[1]]"));
}

/// The result of `expression` over the event whose `data` is `text`.
fn event(expression: &str, text: &str) -> Result<Option<String>, Error> {
    let data = JsonValue::string(text).unwrap();
    let event = json(&format!(r#"{{"data":{}}}"#, data.text()));
    evaluate_with_json(expression, Some(&event), &[]).map(|v| v.map(|v| v.text().into_owned()))
}

#[test]
fn json_text_reads_as_the_value_it_holds() {
    let chat = "data != '[DONE]' ? $json(data)";
    for text in [
        "null",
        "[]",
        "[1]",
        "[[1]]",
        "[null]",
        "{\"a\":[]}",
        "\"\"",
        "false",
    ] {
        assert_eq!(event(chat, text).unwrap().as_deref(), Some(text));
        assert_eq!(
            event("{\"v\": {\"j\": $json(data)}}", text).unwrap(),
            Some(format!(r#"{{"v":{{"j":{text}}}}}"#))
        );
    }
    assert_eq!(event(chat, "[DONE]").unwrap(), None);
    assert_eq!(event("$json(missing)", "1").unwrap(), None);
    assert_eq!(
        event(chat, "\u{feff}{\"a\":1,\"a\":2}").unwrap().as_deref(),
        Some(r#"{"a":2}"#)
    );
}

#[test]
fn text_that_is_not_json_fails_and_runs_nothing() {
    for text in [
        "",
        "hello",
        "{broken",
        "[1,]",
        "{'a':1}",
        "NaN",
        "01",
        "1 2",
        "$string(6*7)",
        "\"\\ud800\"",
    ] {
        assert!(
            matches!(event("$json(data)", text), Err(Error::Failed)),
            "{text}"
        );
    }
    // Only where the expression asks for it.
    assert_eq!(
        event("data", "{broken").unwrap().as_deref(),
        Some(r#""{broken""#)
    );
    let deep = "[".repeat(100_000);
    assert!(event("$json(data)", &deep).is_err());
}

#[test]
fn numbers_in_json_text_keep_their_exact_value() {
    let text = r#"{"id":9007199254740993,"d":[0.12345678901234567890123]}"#;
    assert_eq!(event("$json(data)", text).unwrap().as_deref(), Some(text));
    assert_eq!(
        event("[$json(data).id, $json(data).id]", text)
            .unwrap()
            .as_deref(),
        Some("[9007199254740993,9007199254740993]")
    );
    // Arithmetic never rounds such an integer. Beside another long number in the same text the
    // evaluator declines instead, since it cannot tell which of the two was used.
    assert!(matches!(
        event("$json(data).id + 1", r#"{"id":9007199254740993,"n":5}"#),
        Err(Error::Failed)
    ));
    assert!(matches!(
        event("$json(data).id + 1", text),
        Err(Error::Declined(_))
    ));
    assert_eq!(
        event("$json(data).n + 1", r#"{"id":9007199254740993,"n":5}"#)
            .unwrap()
            .as_deref(),
        Some("6")
    );
}

#[test]
fn json_is_a_name_only_where_it_is_given() {
    assert!(over("$json(data)", r#"{"data":"1"}"#).is_err());
}
