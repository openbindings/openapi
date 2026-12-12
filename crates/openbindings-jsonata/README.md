# openbindings-jsonata

JSONata evaluation with fixed limits, for OpenBindings kinds. The OpenAPI adapter uses it
for a binding whose `input`, `output` or `failure` is a JSONata expression. It knows nothing
of OpenAPI.

```rust
use openbindings::JsonValue;

let order = JsonValue::parse(r#"{"sku": "A-1", "city": "Oslo"}"#)?;
let nested = openbindings_jsonata::evaluate(
    r#"{"item": {"sku": sku}, "ship": {"to": {"city": city}}}"#,
    Some(&order),
    &[],
)?;
assert_eq!(
    nested.unwrap().text(),
    r#"{"item":{"sku":"A-1"},"ship":{"to":{"city":"Oslo"}}}"#
);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`check` says whether a text is a JSONata expression, without running it. `evaluate` takes an
expression, an optional root value that it sees as `$`, and named variables. Without a root
value `$` is undefined. `Ok(None)` is an undefined result, and JSON `null` is a value.

An error says why there is no result and holds no part of the expression or its values:

| Error | Meaning |
| --- | --- |
| `Syntax` | The text is not a JSONata expression |
| `Failed` | The evaluation failed, or its result is not a JSON value |
| `Limit` | The call reached a limit below |
| `Declined` | The evaluator declines an expression it cannot evaluate as the kinds require, such as one where it cannot tell whether a number is copied or computed, and says why |

## Limits

Each call may take 65,000,000 steps, 200,000 bytes of evaluation stack and 8 MiB of memory,
which holds the values given, the evaluation and the result. There is no setting for them.
The steps go mostly to the members of the values read, not to their length. As a guide,
copying a list of 1,600 records such as
`{"id":1000,"name":"user-0","email":"user0@example.com","active":true,"score":12.5,"tags":["a","b"]}`
stays within the steps, and one of 1,700 does not; reshaping a list of 60 GitHub issues, 1.5 MB, took 42
million.

A call blocks its thread until it ends, and nothing interrupts it. In a release build on an
Apple M-series laptop, a small reshape took about 0.85 ms, a check of its syntax about
0.7 ms, and a reshape of 1,000 of those six-member records 240 ms. The first call in a
process also reads the module, which took about 30 ms.

## Numbers

Numbers are IEEE 754 binary64, as in jsonata-js, and a number the expression copies, by
navigation, a variable, a constructor, a condition or a function that copies values, keeps
its exact JSON value. An integer that binary64 cannot hold exactly, such as
9007199254740993, fails the evaluation where arithmetic, a comparison or a cast to text
reaches it. It is never rounded. Where an expression compares, sorts or groups by a number
written with more digits than binary64 keeps, or calls a built-in function whose name it
also binds, the evaluator may decline it, since it cannot always tell whether such a
number is copied or computed. Carry an identifier that can pass 2^53 as a JSON string to
compute with it.

## Other limits of the evaluator

It binds no variables but `status` and `headers`. `$base64encode` and `$base64decode` take
one byte for each character, so text outside the Latin-1 range, or text that is not
Base64, is declined. On `wasm32-unknown-unknown` there is no clock, so it declines `$now`
and `$millis` there.

## Where it differs from jsonata-js

These expressions are known to give a result jsonata-js 2.2.2 does not give, though the kinds
require its result. Each is rare in transforms of API values.

- A number cast to text at 15 significant digits, as in `$string(v)` or `'' & v`, rounds a
  tie to even, where jsonata-js rounds as `toPrecision(15)` does.
- `$formatNumber` writes every digit of a number of 1e21 or more, and writes an integer
  between 2^53 and 1e21 as its shortest decimal padded with zeros.
- Within an evaluation, an object with a member named like an array index, such as `"1"`,
  keeps its members in the order they were added for `$keys`, `$string`, `$spread` and
  `$each`. The result is written in JavaScript's order.
- `$split(s, '')` and regular expressions read text by code point, not by UTF-16 unit, which
  differs for text outside the Basic Multilingual Plane. A pattern's `\u+041` is not read as
  ECMA-262's Annex B reads it.
- `$fromMillis` with a negative zone that has minutes, such as `-0930`.
- `$max` and `$min` skip NaN, `$average` does not overflow, `$round(1, 400)` gives 1, and a
  quotient that reaches Infinity in a test fails. jsonata-js gives a non-finite result,
  which fails the evaluation, or answers the test.
- A partial application of a built-in function, such as `$count(?)(1)`.
- `$number` of hexadecimal, octal or binary text above 2^64 gives NaN.
- A path step that binds `#$i` or `@$v` and builds an array keeps each array, where
  jsonata-js flattens them.
- A `/` just after `[`, `(`, `{`, a unary `-` or a transform's `|` starts a regular
  expression, where jsonata-js reads a division and fails.
- `%` inside an array constructor, a partial application or `$eval` text; upper-case month
  names read by `$toMillis`; `$formatNumber` with 20 fraction digits; an assignment made
  by `$eval` inside a function.
- Where jsonata-js loses a regular expression's result through `??`, or writes into an empty
  input array while grouping, this crate gives the result its documentation describes.

## The module

`src/guest.wasm` is the evaluator, compiled to WebAssembly. Its SHA-256 is
`1280308cfe2c53950c33abccaa96906375f38635de13ad4479dcda69a843d6b7`, which a test checks. The
[wasmi](https://github.com/wasmi-labs/wasmi) interpreter runs it on every target, with a new
instance for each call, so nothing passes from one call to another. The module imports only
its memory. It cannot reach a file, the network or the host.

[`BILL-OF-MATERIALS.json`](BILL-OF-MATERIALS.json) lists the packages it was built from,
jlens-core 0.36.0 (MIT) among them, and
[`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt) holds their notices and those of the
Rust standard library.
