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
- `worker.mjs` routes jobs. JSON payloads cross as strings, so no number passes through a
  JavaScript Number.
- `run.mjs` starts the origins, writes the workerd configuration, runs the checks, then
  measures in fresh workerd processes.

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
4. A 401 to the first request under three hosts: Fetch with host-managed replay, Fetch
   with strict admission, and a scripted host in the same isolate that declares no replay.
5. An unmapped 404 completes with `openbindings.openapi.status` and no data; with
   `failure: ["404"]` its content is the value.
6. The replay assurance each transport entry records, and whether workerd's fetch sends a
   request again when the origin ends the connection after reading the request, on a new
   or a pooled connection, or has closed a pooled connection while it sat idle.
7. A 300-operation document (150 collections, each with a GET by id and a POST; 125 KB of
   OpenAPI, 267 KB once pulled into an OBI document): cold start in fresh workerd
   processes, and the time per warm call.

## Observed

On 2026-11-22, with workerd 1.20260410.1 on darwin-arm64, at adapter revision `05cd6d6`,
all 145 checks passed with no change to the adapter. The Mac has 10 cores and was shared:
its load average was 8 to 16 during the run.

### Replay and the first-request 401

The Fetch companion declares `no_retries: false` on both profiles, since it cannot vouch
for what the platform's fetch does after it hands a request over. So:

- Under strict admission (`ReplayPolicy::RequireNoReplay`) the client refuses every
  request before dispatch (`HostCapability`, reason `Host(Replay)`) and the adapter
  refuses the call with `ERR_REFUSED`. Nothing reaches the origin. Strict admission cannot
  be used with this transport.
- Under `ReplayPolicy::AllowHostManaged` every transport entry records
  `ReplayAssurance::HostManaged`. Every other check passes, but a first-request 401 is an
  ordinary non-2xx, `openbindings.openapi.status` with no data, because the 401 rule
  needs `NoReplayDeclared`, which this transport never records.
- The scripted host declaring no replay turns the same 401 into `CONTEXT_REQUIRED`,
  asking again for the API key at the origin. The challenge holds neither the response
  text, its realm nor the key.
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
| workerd ready after spawn, this Worker (timed from outside) | 27.0 ms | 22.6 to 28.8 |
| The same, a Worker with no Wasm module | 15.3 ms | 15.1 to 15.4 |
| Instantiate the module | 1 ms | 1 to 1 |
| Load: parse and validate the 267 KB document | 70 ms | 69 to 78 |
| First call, operation invoker over Fetch: source analysis, schema preparation, lazy compilation and one request | 83 ms | 82 to 85 |
| Second call | 4 ms | 3 to 4 |
| First call on a second provider: source analysis with compiled code | 15 ms | 15 to 19 |
| Its next call | 0 ms | 0 to 1 |

Warm calls, in milliseconds per call: 15 batches of 200 sequential calls over the three
processes, each after 200 unmeasured calls, as the median and range of the batch means.
The scripted lane does no I/O, so its time is the isolate's CPU time for the adapter, the
SDK and the client; the Fetch lane also waits for the local origin. The process column is
the workerd process's CPU time from `ps` over the same Fetch batches, all threads.

| Path | Scripted, no network | Fetch to the local origin | workerd process CPU, Fetch |
| --- | ---: | ---: | ---: |
| Binding invoker | 0.115 (0.11 to 0.12) | 0.385 (0.345 to 0.52) | 0.45 (0.3 to 0.6) |
| Operation invoker, schemas prepared per call | 1.24 (1.19 to 1.325) | 1.795 (1.65 to 2.1) | 1.9 (1.65 to 2.4) |
| Prepared operation | 0.115 (0.11 to 0.12) | 0.375 (0.335 to 0.45) | 0.3 (0.25 to 0.4) |
| The same request by a plain JavaScript fetch | | 0.085 (0.075 to 0.13) | 0.05 (0.05 to 0.1) |

Wasm linear memory was 10 MiB after the cold path and 17 MiB after every warm batch, in
each process. The module is 11,035,951 bytes, 2,854,830 gzipped at level 9; without its
name section, 9,384,616 and 2,684,964.

### What a Worker host configures

- Pass `ReplayPolicy::AllowHostManaged` to the Fetch companion; strict admission refuses
  every call. A first-request 401 then completes with `openbindings.openapi.status` rather
  than a challenge, so the host re-acquires credentials on its own policy.
- Restrict destinations in the transport. Server URLs come from the document and redirect
  locations from servers, and each hop the adapter follows enters the transport as a new
  request, so a transport that wraps the companion can check every target before
  executing it.
- Keep the conformant document, the providers and prepared operations for the isolate's
  life. Preparing schemas on every call costs about 1.1 ms of the 1.24 ms above; a
  prepared operation costs 0.115 ms.
- Budget the first request in an isolate: here about 154 ms for a 300-operation document
  (instantiation, load and the first call), against 0.4 ms for a warm prepared call.
- Mind the module size against the platform's compressed script limit.

## Limits

Local workerd enforces no CPU or memory limit, and its tail events report `cpuTime` and
`wallTime` as 0, so time here is `performance.now()` inside the isolate, cross-checked
with the process's CPU time. One shared machine, plain HTTP/1.1 on loopback, no TLS and
no remote network. The numbers describe this build and this machine, not the deployed
platform.
