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
| `Declined` | The evaluator declines an expression it cannot evaluate as the kinds require, such as one that reads a number it cannot carry exactly, and says why |

## Limits

Each call may take 65,000,000 steps, 200,000 bytes of evaluation stack and 8 MiB of memory,
which holds the values given, the evaluation and the result. There is no setting for them.
As a guide, copying a list of 2,800 records of about 100 bytes each stays within the steps,
and one of 3,000 does not.

A call blocks its thread until it ends, and nothing interrupts it. In a release build on an
Apple M-series laptop, a small reshape took about 0.7 ms, a check of its syntax about the
same, and a reshape of 1,000 records of about 100 bytes each 110 ms. The first call in a
process also reads the module, which took about 27 ms.

## Numbers

Numbers are IEEE 754 binary64, as in jsonata-js. A number that binary64 cannot hold
exactly, such as the integer 9007199254740993, fails the evaluation when the expression
reads it, whether to copy, compare, compute or write it as text. It is declined, never
rounded. A number the expression does not read does not matter. Carry an identifier that
can pass 2^53 as a JSON string.

## Other limits of the evaluator

It binds no variables but `status` and `headers`. `$base64encode` and `$base64decode` take
one byte for each character, so text outside the Latin-1 range, or text that is not
Base64, is declined. On `wasm32-unknown-unknown` there is no clock, so it declines `$now`
and `$millis` there.

## The module

`src/guest.wasm` is the evaluator, compiled to WebAssembly. Its SHA-256 is
`e1715f09c2324b43600b6fa0b854f847e40638e6235d58cdacaa8bcf797374da`, which a test checks. The
[wasmi](https://github.com/wasmi-labs/wasmi) interpreter runs it on every target, with a new
instance for each call, so nothing passes from one call to another. The module imports only
its memory. It cannot reach a file, the network or the host.

[`BILL-OF-MATERIALS.json`](BILL-OF-MATERIALS.json) lists the packages it was built from,
jlens-core 0.36.0 (MIT) among them, and
[`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt) holds their notices and those of the
Rust standard library.
