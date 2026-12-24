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
number is copied or computed. For the same reason it may decline a result that holds both
such a number and the binary64 number it rounds to, even where both are copied: `$` over
`[9007199254740993, 9007199254740992]` is declined, and either item alone is copied exactly.
Carry an identifier that can pass 2^53 as a JSON string to compute with it, or to return it
beside others.

## Other limits of the evaluator

It binds no variables but `status` and `headers`. `$base64encode` and `$base64decode` take
one byte for each character, so text outside the Latin-1 range, or text that is not
Base64, is declined. On `wasm32-unknown-unknown` there is no clock, so it declines `$now`
and `$millis` there.

## Compatibility and limits with jsonata-js 2.2.2

Building an object from an empty array leaves that array empty, as the kinds direct
(OA31-047), so `{'body': {'value': $$}}` over `[]` holds `[]`. jsonata-js 2.2.2 changes the
array while it builds the object, and gives `[null]`.

`evaluate_with_json` also gives the expression `$json(text)`, which JSONata does not have.
A number copied from the text keeps its exact value. A text that holds both an integer
binary64 cannot hold and a decimal longer than binary64 keeps declines where the expression
computes with either.

Syntax checks can decline dynamic evaluation, partial applications except on
inline lambdas and certain regex patterns. These checks include unselected
branches. Other limits depend on evaluation. Examples include conflicting
accesses to a variable in array siblings, a regex over a subject containing
supplementary characters, splitting such text into UTF-16 units, certain
date pictures, extreme numeric scaling and ambiguous numeric provenance.

Transforms resolve `$clone` in their captured environment at evaluation time.
A custom copier must return an unshared object with scalar fields. Other
shapes decline before any update to protect shared input. A non-function
fails with T2013. An unrelated binding leaves the built-in copier available.
Conflicting reads and writes of the clone binding in sibling array items
also decline.

Direct regex calls match a missing field as the string "undefined".
Null, boolean and finite numeric subjects also use their string values.
Flat numeric arrays join their values with commas. Other non-string
subjects and continuing a coerced match with next() can decline. Built-in
string functions keep their own missing-field behavior.

Aliases, next() and string built-ins share the regex function's UTF-16
search position. Evaluating the same literal again creates a new function.
A search past the end fails even if the pattern accepts an empty match.
Boolean and numeric string offsets use the same conversion as numbers.
Array, object and function offsets decline. Sharing a matcher between
potentially concurrent array items or grouped values can also decline.

Explicit callable arguments get a fresh identity on ordinary calls, including
calls to built-ins. A tail call forwards the value it received. This matters
for equality and for the text inserted by a string-pattern replacement.

A string-pattern replacement can concatenate the JS reference's function
wrapper text. A regex-pattern replacement can invoke a callback. The guest
distinguishes NaN during evaluation from JSON null and declines NaN at the
JSON boundary. A decline means this evaluator cannot guarantee the result.
An output or failure expression can reach a limit after the request was sent.

## The module

`src/guest.wasm` is the evaluator, compiled to WebAssembly. Its SHA-256 is
`4208aa785b0ef9c9144ca055f5d120dffead3178e42bc2d6250f6e29a442a502`, which a test checks. The
[wasmi](https://github.com/wasmi-labs/wasmi) interpreter runs it on every target, with a new
instance for each call, so nothing passes from one call to another. The module imports only
its memory. It cannot reach a file, the network or the host.

[`BILL-OF-MATERIALS.json`](BILL-OF-MATERIALS.json) lists the packages it was built from,
a modified jlens-core 0.36.0 (MIT) among them, and
[`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt) holds their notices and those of the
Rust standard library.
