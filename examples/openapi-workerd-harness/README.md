# OpenAPI adapter on workerd

This harness runs the adapter in workerd, the open-source Workers runtime, locally and
offline. A Worker module loads the adapter's Wasm build and invokes bindings through the
SDK's checked binding and operation invokers. Its transport is the client's Fetch
companion on the Worker profile, which sends each request with `redirect: "manual"`,
credentials omitted and an empty referrer. Local Node origin servers answer with scripted
responses and record every request they receive.

It is qualification code, not a supported Worker package, and CI does not run it.

## Running

It needs Rust 1.99.0 with the wasm32-unknown-unknown target, wasm-bindgen-cli 0.2.129,
Node 22 and a workerd binary. Nothing is fetched: Cargo runs locked and offline against
this directory's own lockfile, and the Worker's global fetch reaches loopback addresses
only.

```sh
python3 tools/verify-openapi-workerd.py --workerd <workerd-binary> [--watchdog <script>]
```

The script builds this crate in release mode for wasm32-unknown-unknown into `target/`,
generates `--target web` bindings, then runs `run.mjs`, which writes
`target/openapi-workerd/results.json` and exits nonzero if any check fails. `--runs`,
`--calls` and `--batches` size the measurement. `--watchdog` runs each step under a
memory watchdog taking `<stdout-file> <status-file> -- <command>`.

The crate is its own Cargo workspace because it adds `dynamic-openapi-client-fetch`,
which the adapter's workspace graph does not carry. Its lockfile started from the root
lockfile and keeps every version the two share.

## Parts

- `src/lib.rs` exports `invoke_binding`, one binding through `BindingInvokerExt` that
  records each transport entry (target, header names, dispatch, replay assurance and
  status); `pull_source`; and `load` and `call`, which keep a saved document for the
  isolate's life and call it by the binding invoker, the operation invoker or a prepared
  operation, on the Fetch lane or on a scripted lane that answers without a network.
- `src/coldstart.rs` exports the steps of a first request one by one (`cs_setup`,
  `cs_parse`, `cs_validate`, `cs_source`, `cs_analyze`, `cs_prepare`, `cs_call`) and
  `cs_reset`, for the cold-start measurement below.
- `worker.mjs` routes jobs. JSON payloads cross as strings, so no number passes through a
  JavaScript Number.
- `run.mjs` starts the origins, writes the workerd configuration, runs the checks, then
  measures in fresh workerd processes.
- `coldstart.mjs`, `trace.mjs` and `warmup.mjs` measure the cold start; `workerd.mjs`
  holds what the runners share.

The configuration uses compatibility date 2026-04-10 with `enable_request_signal` and
`no_nodejs_compat`. The other flags of the client's Worker profile, `url_standard`,
`fetch_standard_url`, `brotli_content_encoding` and `http_headers_getsetcookie`, are
defaults by that date, and workerd refuses to start when a flag its date implies is named.
The `internet` service allows `local` addresses only.

## What it checks

1. A GET with path and query parameters and a header API key: one request, at the
   target the kinds expand, carrying the key and the declared `Accept`.
2. A POST whose JSON body holds numbers no binary float keeps: the origin receives the
   exact text, and the 201 value keeps it.
3. A cross-origin 307 on a POST carrying an API key and a bearer token: the adapter
   receives the 307 and sends the next hop itself, and the second origin receives the
   repeated POST with neither credential. A same-origin 307 keeps both.
4. A 401 to the first request under three hosts: Fetch with host-managed replay, for a
   GET and for a POST; Fetch with strict admission; and a scripted host in the same
   isolate that declares no replay.
5. An unmapped 404 completes with `openbindings.openapi.status` and no data; with
   `failure: ["404"]` its content is the value.
6. The replay assurance each transport entry records, and whether workerd's fetch sends a
   request again when the origin ends the connection after reading the request, on a new
   or a pooled connection, or has closed a pooled connection while it sat idle.
7. A 300-operation document (150 collections, each with a GET by id and a POST; 125 KB of
   OpenAPI, 252 KB once pulled into an OBI document of natural operations): cold start in
   fresh workerd processes, and the time per warm call.

## Observed

On 2026-11-23, with workerd 1.20260410.1 on darwin-arm64, at adapter revision `4649da5`
with the client at `90b9724`, all 148 checks passed, with a release module of 11,949,511
bytes, 3,122,794 gzipped. Its scripted lanes were within 1 percent of the tables below and
its Fetch lanes within 10 percent (a warm binding call over Fetch 0.395 ms, a prepared call
0.345 ms), and the cold steps within 3 ms of them, but for workerd's ready time, a median
of 30 ms over runs of 21.9 to 30.5, with the shared Mac's load average about 2 to 4. The
runs before it that day with the same client, at `dcd3932`, `1234153`, `cdb95d9`,
`cfb65ef` and `c42ac66`, also passed all 148, within about 10 percent of the tables, with
modules of 11,949,042, 11,950,058, 11,946,575, 11,939,932 and 11,925,399 bytes. The tables
come from the run earlier that day at `b58566e` with the client at `e7830c1`, which also
passed all 148. The Mac has 10 cores and was shared: its load average was about 2 to 6
during the runs at `c42ac66` to `dcd3932` and 5 to 7 during the earlier. The
run before those, at `7db39aa` with the client at `76e711b`, also passed 148, with timings
within a few percent of these. The first run, at
`05cd6d6`, passed its 145 checks; the 401 rule and the pulled operations have changed
since, as below.

### Replay and the first-request 401

The Fetch companion declares `no_retries: false` on both profiles, since it cannot vouch
for what the platform's fetch does after it hands a request over. So:

- Under strict admission (`ReplayPolicy::RequireNoReplay`) the client refuses every
  request before dispatch (`HostCapability`, reason `Host(Replay)`) and the adapter
  refuses the call with `ERR_REFUSED`. Nothing reaches the origin. Strict admission cannot
  be used with this transport.
- Under `ReplayPolicy::AllowHostManaged` every transport entry records
  `ReplayAssurance::HostManaged`. A first-request 401 to the GET is `CONTEXT_REQUIRED`,
  asking again for the API key at the origin: a safe method requested no effect, so the
  401 answers the call whatever the platform resent (ruling R3-4). A first-request 401 to
  the POST is an ordinary non-2xx, `openbindings.openapi.status` with no data, since a
  host that does not report resends may have sent it twice (R3-1). At `05cd6d6`, before
  R3-4, the GET's 401 was an ordinary non-2xx too.
- The scripted host declaring no replay turns the same 401 into `CONTEXT_REQUIRED` as
  well. Neither challenge holds the response text, its realm or the key.
- Local workerd sent no request twice. When the origin ended the connection after reading
  a GET or a POST, on a new or on a pooled connection, the origin received it once and the
  adapter completed with `ERR_EXECUTION_FAILED` from its one transport entry. When the
  origin had closed a pooled connection while it sat idle, the next GET or POST reached the
  origin once, on a new connection, and succeeded; whether workerd first wrote to the
  closed connection cannot be seen from the origin.

These probes describe local workerd only. A deployed Worker's fetch leaves through the
platform's network, which this harness does not exercise.

### Time and size

Cold start, three fresh workerd processes, timed inside the isolate (`performance.now()`
advances in 1 ms steps there):

| Step | Median | Range |
| --- | ---: | ---: |
| workerd ready after spawn, this Worker (timed from outside) | 22.0 ms | 21.9 to 22.7 |
| The same, a Worker with no Wasm module | 14.7 ms | 14.6 to 15.2 |
| Instantiate the module | 1 ms | 1 to 1 |
| Load: parse and validate the 252 KB document | 68 ms | 68 to 68 |
| First call, operation invoker over Fetch: source analysis, schema preparation, lazy compilation and one request | 83 ms | 82 to 84 |
| Second call | 5 ms | 4 to 5 |
| First call on a second provider: source analysis with compiled code | 13 ms | 12 to 14 |
| Its next call | 1 ms | 0 to 1 |

Warm calls, in milliseconds per call: 15 batches of 200 sequential calls over the three
processes, each after 200 unmeasured calls, as the median and range of the batch means.
The scripted lane does no I/O, so its time is the isolate's CPU time for the adapter, the
SDK and the client; the Fetch lane also waits for the local origin. The process column is
the workerd process's CPU time from `ps` over the same Fetch batches, all threads.

| Path | Scripted, no network | Fetch to the local origin | workerd process CPU, Fetch |
| --- | ---: | ---: | ---: |
| Binding invoker | 0.115 (0.11 to 0.115) | 0.36 (0.33 to 0.445) | 0.35 (0.3 to 0.6) |
| Operation invoker, schemas prepared per call | 2.26 (2.245 to 2.285) | 2.69 (2.64 to 2.77) | 2.75 (2.6 to 3.2) |
| Prepared operation | 0.115 (0.115 to 0.12) | 0.34 (0.33 to 0.38) | 0.3 (0.25 to 0.35) |
| The same request by a plain JavaScript fetch | | 0.075 (0.07 to 0.09) | 0.05 (0.05 to 0.05) |

The operation invoker's per-call cost rose from 1.24 ms at `05cd6d6` because a pulled
operation now declares a natural input and an output schema, which it prepares on every
call; a prepared operation is unchanged. Wasm linear memory was 9.4 MiB after the cold
path and 15.4 MiB after every warm batch, in each process. The release module is
11,858,395 bytes, 3,093,757 gzipped at level 9; without its name section, 10,132,178 and
2,913,979. The recommended build below is 5,895,019 bytes, 1,948,743 gzipped.

### What a Worker host configures

- Pass `ReplayPolicy::AllowHostManaged` to the Fetch companion; strict admission refuses
  every call. A first-request 401 to GET, HEAD or OPTIONS then asks for credentials again;
  one to another method completes with `openbindings.openapi.status`, so the host
  re-acquires credentials for those on its own policy.
- Restrict destinations in the transport. Server URLs come from the document and redirect
  locations from servers, and each hop the adapter follows enters the transport as a new
  request, so a transport that wraps the companion can check every target before
  executing it.
- Keep the conformant document, the providers and prepared operations for the isolate's
  life. Preparing schemas on every call costs about 1.1 ms of the 1.24 ms above; a
  prepared operation costs 0.115 ms.
- Budget the first request in an isolate: here about 152 ms for a 300-operation document
  (instantiation, load and the first call), against 0.34 ms for a warm prepared call.
  The recommended build below cut it from 156 to 123 ms in the cold-start study.
- Mind the module size against the platform's compressed script limit: the release build
  is now 3.09 MB gzipped, over a 3 MB limit, and the recommended build 1.95 MB.

## Recommended deployable build

From the cold-start study below: fat LTO, `opt-level = "s"`, `codegen-units = 1`, names
stripped, and no wasm-opt.

```toml
[profile.deploy]
inherits = "release"
lto = "fat"
opt-level = "s"
codegen-units = 1
strip = "symbols"
```

`strip = "symbols"` and `wasm-bindgen --remove-name-section` give the same module. This
is the `cs-fat-s` profile with names removed: in the study it took the first request from
156 to 123 ms and the module from 2.90 to 1.83 MB gzipped, left warm calls unchanged, and
cut the process's CPU across threads during the first request from 510 to 320 ms. A full
build took 51 s at a 2.6 GB peak. `opt-level = "z"` is smaller but slower (141 ms, warm
calls about 15% slower); every wasm-opt level tried made the first request slower; thin
LTO with `opt-level = "s"` (131 ms, 2.18 MB) is the fallback when build time matters. At
`b58566e` this build is 5.90 MB, 1.95 MB gzipped (5.86 MB and 1.93 MB at `7db39aa`).

## Cold start

```sh
python3 tools/measure-openapi-workerd-coldstart.py --workerd <workerd-binary> \
  [--wasm-opt <binary>] [--watchdog <script>] [--runs 5] [--trace] <variant>...
```

A variant names a Cargo profile of this crate (`release` or one of the `cs-*` profiles in
`Cargo.toml`), wasm-bindgen and wasm-opt arguments, V8 flags for workerd, and runner
options; the script lists them. Each variant's results land in
`target/openapi-workerd-coldstart/<variant>/results.json`.

`coldstart.mjs` pulls the 300-operation description in a workerd process of its own, then
starts a fresh process per run. Its first request runs the steps once from an
uninstantiated module, timing each inside the isolate: instantiate; setup, which copies
the 267 KB saved document into Wasm memory and builds the provider; the SDK's parse and
validation; finding the binding's source; the adapter's source analysis, through
`SourceChecker`, which caches the analysis in the provider as an invocation's preparation
does; the operation invoker's schema preparation with the default evaluator; then calls
through the prepared operation and the binding invoker, scripted and over Fetch. A second
request repeats the steps five times with fresh objects on compiled code, then times
batches of calls. Cold minus warm is what the isolate pays once.

- `--trace` adds a process with V8's `--trace-wasm-compilation-times`; the Worker logs
  each step boundary, and `trace.mjs` charges each compiled function to its step and, by
  the module's name section, to its crate.
- `--binding-only` makes the first request call through the binding invoker alone: no
  operation schemas are prepared and no values validated.
- `--warmup` serves `warmup.mjs`, which runs the steps on a small document of its own at
  module evaluation, before any request, in a second instance of the same compiled module.
  Code compiled for it stays with the module; its state stays with that instance, which
  its bindings module keeps for the isolate's life: 1.9 MiB of linear memory here, 2.7 MiB
  when the whole warm-up runs, beside the serving instance's 8.3 MiB.

### What the first request costs

At adapter revision `05cd6d6`, release build as committed, 300 operations (a 267 KB saved
document of native-request operations), five fresh processes on a quiet machine (load
average about 2), medians: the first request, through the first prepared call over
Fetch, took 156 ms; the same steps on compiled code took 20 ms. The trace charges 86 ms
to Liftoff compiling 1,694 functions (2.5 MB of function bodies, about 29% of the code
section) on the request's thread, the first time each runs. Compiling everything at
startup instead (`--no-wasm-lazy-compilation`, a V8 flag no deployment can set) leaves
61 ms, of which about 18 ms is validation's one-time work in each instance and most of
the rest is code running at V8's baseline tier before optimized code arrives. Meanwhile
TurboFan recompiles hot functions on other threads: the workerd process used about 510 ms
of CPU across threads during that 156 ms request.

| Step | Cold | Warm | Liftoff compile |
| --- | ---: | ---: | ---: |
| Setup (document into Wasm memory) | 5 | 1 | 2 |
| SDK: parse, validate, find the source | 67 | 4 | 38 |
| Adapter: source analysis | 45 | 13 | 19 |
| SDK evaluator: operation schema preparation | 22 | 2 | 16 |
| First calls (scripted, then Fetch) | 16 | 1 | 11 |

Validation's compilation is mostly `regex`, `jsonschema`, `referencing` and the SDK's
JSON code; the analysis's is mostly the client's.

| Build | Size, gzip | First request | Warm steps | Warm prepared call, Fetch |
| --- | ---: | ---: | ---: | ---: |
| `release` (thin LTO, `codegen-units = 1`) | 11.17 MB, 2.90 MB | 156 ms | 20 ms | 0.355 ms |
| `cs-fat-s` (fat LTO, `opt-level = "s"`), name section removed | 5.55 MB, 1.83 MB | 123 ms | 22 ms | 0.355 ms |
| The same, binding invoker only | 5.55 MB, 1.83 MB | 110 ms | 20 ms | 0.370 ms |
| The same, warm-up at module evaluation | 5.55 MB, 1.83 MB | 104 ms | 23 ms | 0.365 ms |

Other builds, wasm-opt and V8 flags were measured too; the cold-start hand-back has the
full table. wasm-opt (binaryen 132) made the first request slower at every level tried.

### Random values outside a request

The warm-up gets as far as the source analysis. Validation then traps: building the SDK's
fixed-schema validators reaches `jsonschema::ValidationOptions::default`, which seeds
`ahash` from `getrandom` once per instance, and Workers refuse random values outside a
request. The report keeps the refusal's text and the Wasm frames that asked. With
`--warmup-fill-random`, a measurement only, the discarded warm-up instance receives fixed
bytes instead, the whole warm-up runs, and the first request takes 56 ms at the price of
about 80 ms more startup.

## Limits

Local workerd enforces no CPU or memory limit, and its tail events report `cpuTime` and
`wallTime` as 0, so time here is `performance.now()` inside the isolate, cross-checked
with the process's CPU time. One shared machine, plain HTTP/1.1 on loopback, no TLS and
no remote network. The numbers describe this build and this machine, not the deployed
platform.
