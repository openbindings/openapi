# OpenBindings for OpenAPI

Turn an OpenAPI description into operations an OpenBindings caller can use. The adapter checks the source, describes its kind, pulls operations
and bindings into an OpenBindings interface document (OBI) and invokes
bindings through a transport you provide.

| Goal | Start here |
| --- | --- |
| Work directly with an OpenAPI document in Rust | [Sightread OpenAPI](https://github.com/endpin/sightread-openapi), the standalone client used by the adapter |
| Inspect a source, import operations or invoke a binding through the SDK | [OpenAPI adapter](crates/openbindings-openapi/README.md) |
| Serve operations from an existing OBI over HTTP | [Optional exposure crate](crates/openbindings-openapi-exposure/README.md) |

## Try the authoring example

From the repository root with Rust 1.99 and access to the pinned dependencies:

```sh
cargo run --locked -p openapi-authoring-consumer --example author
```

The [example](examples/openapi-authoring-consumer/examples/author.rs) maps
`GET /items` to `catalog.lookup` and prints the resulting OBI. It does not contact
an HTTP service. Compare the operation and binding with the original path.

## Integration

The packages are unpublished. This repository depends on the SDK at
`1db9df70cda7241aa9b2d7f57900de526c876e17` and the independent client at
`ece3145e933bdee43f674022297a8791ceb76bc2`. The SDK defines the traits.
This project supplies the OpenAPI kind implementation.

Use `OpenApi::default()` to describe the kinds, check a proposed source and pull a
source, through the SDK's checked `KindDescriptorExt`, `SourceCheckerExt` and
`SourcePullerExt`. Use `OpenApi::with_transport` with application-owned execution to
invoke, through `BindingInvokerExt` or the SDK's `DefaultOperationInvoker`. The
[JSON-path consumer](examples/openapi-json-path-consumer/) shows pull, save/reload and
invocation with exact JSON, including authenticated calls, received responses and
followed redirects. The independent [authoring consumer](examples/openapi-authoring-consumer/)
checks a source, reads what it offers through a pull and authors an OBI with its own keys
from either document carrier, including supplied-resource recovery, and the
[minimal consumer](examples/openapi-invocation-only/) guards dependency isolation.

## Preview kinds and request mapping

The adapter provides the private `local.openapi-3.0.r3`, `local.openapi-3.1.r3` and `local.openapi-3.2.r4`
kinds, and the experimental private preview `local.openapi-2.0.r3`; the earlier `local.openapi-json-probe.r1`, `local.openapi30-json-probe.r1`,
`local.openapi-3.1.r2`, `local.openapi-3.0.r2` and unreleased `local.openapi-3.2.r3`
labels are retired and refused. Source
data carries the entry `document`, embedded as a JSON object or as JSON text, and an
optional `location`; binding data carries `path`, lowercase `method` and, where the
declarations do not decide it, the request `media`. When a binding names a request
media type, pull judges its body against the selected representation. Both source
and binding data are closed but for `x-` members.
An operation's input is the native request, or a member map in the binding names the
input member that fills each slot; an output member map can likewise place a 2xx's
content and header fields in one object. `input`, `output` and `failure` can each be a
JSONata expression instead, which the
[`openbindings-jsonata`](crates/openbindings-jsonata/README.md) crate evaluates with no
setup. A call reads context `server` and `security`,
and credentials at `credentials[<destination origin>][<scheme name>]`, keyed by the
canonical origin of the request's actual destination; a missing value is asked for with a
`{message, schema}` challenge. A final non-2xx completes with
`openbindings.openapi.status` unless the binding's `failure` keys or `failure` expression
map it, and a response
that cannot become a value with `openbindings.openapi.response`; a 401 answering the
call's only transmission asks for the destination's credentials again. A pull offers each
operation it can represent as a natural operation that runs with no evaluator: a closed
input of the parameters' own names and `payload`, a binding under `<operation>.<source>`
whose member map places those members, an output from the success responses, and the
schemas they refer to, relocated. To expose a required object payload's own members as
the operation's input, an author can write `"body": "*"` in the binding's input map.
Pull keeps and judges that map. Pull first matches an existing binding by path and
method. If only the path template names changed, it proposes the new path and keeps
the input member at each position. If the target moved elsewhere, the generated
binding key can identify it by its `operationId`. Pull proposes the new path and method
and reports any changes to the operation's input and output. An unmatched binding's
`details.renameCandidates` lists new bindings whose input and output would allow reuse
through an alias. Schema annotations do not affect this match. A matching target that
pull omits appears by its operation key, with the reason in the omission entry.
An empty input with no output gives no rename evidence.
Reloaded documents must pass SDK validation before invocation. It
implements no published OpenAPI binding standard. The kinds follow the third revision of
the project's candidate `openbindings.openapi-3.1@1` text, and its conformance corpora run
as tests, which keep these totals current. The coverage files record profile refusals and
known differences.
the 3.1 corpus's 741 vectors give 727 passes and 9 refusals, with 5 known differences,
the 3.2 delta corpus's 394 vectors give 384 passes and 10 refusals,
the 3.0 delta corpus's 112 vectors give 112 passes and 0 refusals,
and the 2.0 delta corpus's 318 vectors give 318 passes and 0 refusals.
Each is a whole corpus of the specification commit that its `PROVENANCE.md` names.

## Supported requests and responses

The finite profile admits GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS and anonymous bodyless TRACE for OpenAPI 3.0
and 3.1, supplied references, declared servers with variables or a caller's base URL,
path, query, header and cookie parameters, `content` parameters, JSON, text, Base64,
form-urlencoded and multipart form request bodies, finite responses read by their
received media, followed redirects, and
caller-supplied API keys, HTTP Basic credentials and bearer, OAuth 2 and OpenID Connect
tokens. No request schema is evaluated, and no security acquisition, implicit fetching,
automatic retry or full OpenAPI coverage is claimed. The adapter reads JSON and YAML entry
documents. Pull does not judge a binding that carries a JSONata expression. The client encodes literal Unicode
path text. OpenAPI 3.2 also offers the HTTP tokens declared under `additionalOperations`.
A binding selects the exact case with `additionalMethod`. These calls carry no safe or idempotent retry assumption. Under OpenAPI 3.2, a final 2xx
JSON sequence delivers each record, and a final 2xx `text/event-stream` with content each
dispatched event, as its own output value; other streaming delivery
remains outside the invocation profile. See the
[complete package guide](crates/openbindings-openapi/README.md) for the kind contract,
each role, what is refused for now, budgets, security policy and pull reports; its
[embedding](crates/openbindings-openapi/README.md#embedding) section, first, says how a
native or Worker host binds a transport, enforces destinations, records evidence and
answers a challenge, with an example of each host.

## Serving operations over HTTP

The optional [`openbindings-openapi-exposure`](crates/openbindings-openapi-exposure/README.md)
crate describes operations at a host's own HTTP addresses and reads requests for them.
It generates OpenAPI 3.2 by default. Use `describe_for(&address, Edition::V31)` to
generate OpenAPI 3.1. The adapter does not depend on it.

## Swagger 2.0

The Swagger 2.0 preview, `local.openapi-2.0.r3` (`KIND_20`), is a partial implementation
beside the unchanged 3.x kinds. It reads documents carrying the original `swagger` marker
`"2.0"`, not one that also carries an `openapi` marker. It takes the same `document` and
`location` source data, and binding data of `path` and a lowercase `method`: `get`, `put`,
`post`, `delete`, `options`, `head` or `patch`. Destinations come from the effective
`host`, `basePath` and `schemes`, and no origin is invented when retrieval information is
missing. It sends `body` parameters under the declared media and `formData` parameters as
forms, files included. Arrays of arrays outside the body are outside it. It claims no full Swagger 2.0
conformance. The totals above describe only the vectors tested. See the guide's
[Swagger 2.0 preview](crates/openbindings-openapi/README.md#swagger-20-preview).

## Development and verification

The incremental-auth performance check remains unresolved and deferred with
its original budgets unchanged. The stopped measurement examples are compiled and
linted but never run by CI. This repository carries no historical loop evidence.
The Wasm probes run in Node, not in a browser or a Worker runtime: native HTTP and
local Node/Wasm probes do not establish browser/Worker network support or a released
TypeScript interface API. The [workerd harness](examples/openapi-workerd-harness/) runs
the adapter in a local, offline workerd through the client's Fetch companion, with
`python3 tools/verify-openapi-workerd.py`; it is qualification code that CI does not run,
and its README records what it observed and the recommended deployable Wasm build.

Use Rust 1.99.0 with the wasm32-unknown-unknown target, wasm-bindgen-cli 0.2.129,
Node 22.19.0, npm and Python 3.13+. With dependency caches populated:

```sh
cargo build --locked --offline
cargo test --locked --offline
npm ci --offline --ignore-scripts
python3 tools/attribution.py --check
python3 tools/verify-openapi-authoring.py --wasm
python3 tools/verify-openapi-json-path.py --wasm
python3 tools/verify-openapi-invocation-only.py
```

The verifiers generate independent consumers under `target/`, preserve selected
lockfile versions, and check a single source identity for each SDK package and the
exact client revision. They run each consumer's tests and lints, check that the `openbindings`
crate gains no OpenAPI dependency and that the minimal consumer needs no schema evaluator, reqwest,
Tokio or wasm-bindgen, and with `--wasm` run the consumer's Node/Wasm probe. Each writes a
receipt with the hashes of the inputs it tested, the commit checked out and its
commands; with `--wasm` it also keeps the probe's summaries, such as the kinds the
JSON-path probe exercised. They require no SDK checkout in the source-Git mode.
To verify a client change before publishing its Git revision, set Cargo's path
override to the client crate and set `OPENAPI_CLIENT_CHECKOUT_REV` to its full
commit hash. The verifier checks that the checkout is clean and descends from the
pinned revision. The normal check uses the pinned Git source.

For a supplemental check of Q140 and S037, run
`python3 tools/verify-openapi-host-limits.py`. It runs the ordinary conformance
tests before and after, retaining their two known differences. A temporary copy runs
just those two vectors with the guest evaluation step budget set to zero. The
check verifies guest exhaustion and the distinct input and response outcomes.
This checks the fixture host condition independently of the shipped limits.

To check how JSONata expressions are contained, run
`python3 tools/verify-jsonata-containment.py`. It runs hostile expressions and values against
the shipped limits, on this machine and inside a WebAssembly host in Node, then cancels calls
while an expression runs, checks the call after each stop, and ends with the replay above. It
needs the wasm32-wasip1 target.

Network tests can bind within an assigned range of loopback ports when
`OPENAPI_TEST_PORT_RANGE` is set, for example `19940-19949`.

Archive qualification packages only an explicitly supplied clean cached SDK source:

```sh
python3 tools/verify-openapi-json-path.py --archives --wasm --sdk-source <cached-sdk-checkout>
python3 tools/verify-openapi-authoring.py --archives --wasm --sdk-source <cached-sdk-checkout>
python3 tools/verify-openapi-invocation-only.py --archives
```

The SDK source must have the pinned tree, unchanged tracked files and no tracked
symlinks. The pinned revision, checkout commit and tree identity are recorded in the generated receipt.
Extracted SDK packages are patched for both their original Git dependencies and
normalized registry dependencies; no source checkout may escape into the archive
consumer graph. The minimal archive consumer checks the preceding JSON-path
receipt's input and extracted-package hashes before using that snapshot.

CI requires full adapter tests on Linux, macOS and Windows, the independent
consumers, extracted Cargo archives, and both Node/Wasm probes. CI also runs
`cargo deny check advisories licenses sources`; vulnerabilities, yanked versions, and
licenses or sources that `deny.toml` does not allow fail, and every
advisory ignore requires an ID and a written reason there. The fixture-specific
`-text` attribute preserves literal CRUD exchanges on every host.
The JSONata evaluator is a WebAssembly module in the `openbindings-jsonata` crate, built
elsewhere. `DEPENDENCIES.json` records its hash, and its own inventory and notices ship in
that crate. `tools/module_packages.py` turns that inventory into a manifest, and CI checks the
packages in it against the advisories too.
Regenerate `DEPENDENCIES.json` and `THIRD-PARTY-NOTICES.txt` after dependency changes
with `python3 tools/attribution.py`; CI checks both against the offline locked
Cargo graph and installed pinned TypeScript sources. Their `-text` attributes
preserve the generated bytes on every host. A package whose sources lack its own license
terms fails until its upstream text, from the commit it was published from, is stored in
`tools/attribution/retrieved`. Qualification consumers alone enable
the client's non-default `qualification` feature for owner counters.
[PROVENANCE.md](PROVENANCE.md) maps the clean import to SDK source paths.
