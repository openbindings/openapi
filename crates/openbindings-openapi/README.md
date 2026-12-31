# OpenAPI adapter

Start with [embedding](#embedding) for Rust setup or [pull and scope](#pull-and-scope)
to see what can be imported. For an existing binding, see [invocation](#invocation-details)
and [authentication](#authenticated-calls). The [verification guide](#verification)
explains how to check changes.

The OpenAPI kind adapter implements kind description, source pull and binding invocation
for three private kinds and an experimental private preview kind. Its `OpenApi<T>` provider also implements the kind descriptor's
`checkSource` operation.

| Source kind | Documents | Exported constant | Main fixture version |
| --- | --- | --- | --- |
| `local.openapi-3.2.r4` | `openapi` 3.2.x, read under OpenAPI 3.2.1; [records and events](#records-and-events) | `KIND_32` | 3.2.1 |
| `local.openapi-3.1.r3` | `openapi` 3.1.x, read under OpenAPI 3.1.2 | `KIND_31` | 3.1.2 |
| `local.openapi-3.0.r3` | `openapi` 3.0.x, read under OpenAPI 3.0.4 | `KIND_30` | 3.0.4 |
| `local.openapi-2.0.r3` | `swagger` `"2.0"`; an experimental partial [preview](#swagger-20-preview) | `KIND_20` | — |

The unreleased `local.openapi-3.2.r3` label is retired: every role refuses it as an
unknown kind ([roles and kinds](#roles-and-kinds)).

### Records and events

A final 2xx JSON sequence is read record by record, and a final 2xx event stream event by
event, always under `local.openapi-3.2.r4`, and under the 3.0 and 3.1 kinds where the binding
sets `responseRecords` (OA31-137 to OA31-143). The Swagger 2.0 kind does the same (OA20-014),
except for a response whose schema is a `file`, which stays one Base64 value (OA20-042):

```json
{"path": "/chat", "method": "post", "responseMedia": "text/event-stream", "responseRecords": true,
 "output": "data = '[DONE]' ? () : $json(data)"}
```

- A final 2xx response whose content is a JSON sequence the binding accepts
  (`application/json-seq` or a `+json-seq` type, `application/jsonl` or
  `application/x-ndjson`) delivers each record as its own output value, an
  array only when the record is one. The binding's `output` applies to each record once. It
  is not applied again at the end of the sequence. In an output map, `"*"` places the
  members of a record that is an object, and any other record fails the call
  (`openbindings.openapi.response`).
- A final 2xx response with content in `text/event-stream` that the binding accepts
  delivers each event it dispatches (WHATWG HTML, "Server-sent events") as its own output
  value, an event object: `data`, a string, then `event` and
  `id`, strings, and `retry`, an integer, each only when the event's own block supplied a
  valid one. `data` lines are joined with LF and never parsed as JSON. A block without
  `data` dispatches nothing, and nothing is implied: no `message` type, no last event ID
  carried over, no reconnection. The binding's `output` applies to each event once.
- An empty sequence, or a stream that dispatches no event, delivers no output values.
  An empty line in `application/x-ndjson`, which a server can send to keep a quiet connection
  open, is no record (OA31-138, OA32-021). In `application/jsonl` a blank line is malformed.
- A complete `application/json` array is still one output value, unchanged. A non-2xx
  JSON sequence or event stream is read whole for `failure` mapping and diagnostics: in 3.2 as
  one array of its records or events, `[]` when there are none, and in the others as the one
  value it gives without `responseRecords`. A 204, a 304, an empty 205 and a response to HEAD
  have no content to read, whatever their `Content-Type`.
- When a record is malformed, a mapping fails or the body fails, the values already
  delivered stay delivered, and the call then fails (`openbindings.openapi.response`, or
  `ERR_EXECUTION_FAILED` for a failed body). A JSON sequence or an event stream that is
  cut off delivers the records or events that ended in its received octets, whether the
  host offered or retained them, and the call then fails with `ERR_EXECUTION_FAILED`. The
  record or event it was cut off in is discarded, even when its octets are valid JSON.
  A host that offers content can also end the exchange itself, at a deadline for example,
  while records or events it offered still wait to be read. Those are dropped.

Records and events are delivered as they arrive only when the transport offers the
content through its `TransportReport` while receiving it. Otherwise they are read from the
retained content once the response ends. Either way, the configured limits still apply.
The kinds promise no unbounded streaming, and no streaming on every host. A stream that never
ends goes on until the caller cancels. The limits then hold for what is held, which is one
record or event at a time: `limits.body_bytes` for the octets of one record, of one line of an
event stream and of what one event keeps, `limits.nodes` and `limits.depth` for its value, and
the SDK's 32 MiB for its JSON text. Values already delivered, and any number of comments and
blank lines, add up to nothing, so a server can keep a call open and send for as long as it
likes. A host that wants a total sets `limits.stream_bytes`. Content that the host does not
offer as it arrives is held whole, and stays within `limits.body_bytes` as a whole.
Without `responseRecords`, a Swagger 2.0, 3.0 or 3.1 binding gives such content as one value once it is
complete, an event stream as one string.

## Embedding

A host names this crate alone. It re-exports what a transport and the options need from
the one client revision it is built with: `Cancellation`, `Diagnostic`, `Header`,
`Outcome`, `Limits`, `GraphLimits`, `ResourceInput`, and the client's `transport` and
`diagnostics` modules. A transport companion, the client's reqwest companion on a native
host or its Fetch companion in a Worker, must come from the client revision pinned in the workspace manifest.

**One source, one transport.** An `OpenApi` provider holds one source's analysis and, once
bound, one transport. `OpenApi::default()` or `OpenApi::new(options)` describes, checks
and pulls; `with_transport` binds a transport to invoke; `share(transport)` returns another
provider bound to another transport over the same options and analysis, for the cost of
two reference counts, so a transport can be bound per tenant, per deadline or per call.
The cache holds one source: a call, check or pull of another source replaces it, so a host
serving several sources keeps one provider for each and owns that map and its eviction.
Each use compares the source's whole data with the cached one's. To judge many bindings of
one source, `prepare_source(source, &cancellation)` reads it once, and the returned
`PreparedSource` answers `preflight_details` for each binding key.

To compare two source snapshots, call `implicit_request_media(binding_key)`
on each prepared source. For a body under any method without a binding `media`,
`RequestMediaElection::Format` carries the canonical type and
`Open` means the author needs to choose. `None` means no comparison is
available, including for an explicit selection or unavailable profile. This
inspection predicts neither the presence of a body nor successful dispatch.
`request_line(binding_key)` gives the method and path, such as `DELETE` and `/orders`, so
that a host can say when a new version sends another request. `None` means it cannot be
told. The path is text from the description: cut and escape it before showing it.
`description()` gives the client's own reading of the source, so that a host which needs
more of it does not read the text a second time. `None` means that the source cannot be
used, and `error()` says why.

Analysis is synchronous: the first call, check or pull of a source analyzes every
operation inside one `poll`, which on Workers is request CPU. So is each
[JSONata expression](#jsonata-expressions) a binding carries. `kind_for(text)` picks
`KIND_32`, `KIND_31` or `KIND_30` from a JSON document's `openapi` version. A host
importing YAML
calls `check_description_yaml` on the original bytes before converting it to JSON. It
can also pass through the original JSON or YAML text as `document`.

**Hosts.** [`examples/native_host.rs`](examples/native_host.rs) runs the reqwest companion
behind a destination check, records each request's status and the diagnostics of a 503
nothing maps, and answers the credential challenge its first call meets (`cargo run -p openbindings-openapi --example
native_host`). [`worker_host.rs`](https://github.com/openbindings/openapi/blob/main/examples/openapi-workerd-harness/examples/worker_host.rs)
runs the Fetch companion on the Worker profile. Workers Fetch may resend a request on its
own, so strict replay admission refuses every request there; a Worker host uses
`ReplayPolicy::AllowHostManaged`, and then a 401 to a method that is not safe completes
with `openbindings.openapi.status`, while GET, HEAD and OPTIONS still ask for credentials.
The [workerd harness](https://github.com/openbindings/openapi/tree/main/examples/openapi-workerd-harness) ran its 148 checks on
workerd at adapter revision `4649da5` with the client at `90b9724`; it is qualification
code CI does not run.

**Destinations.** The adapter never fetches. Every request, each followed redirect
included, reaches `Transport::execute`, where the host applies its destination policy, at
every network hop after DNS resolution and through any proxy. A transport refusing a
request returns `Outcome::not_dispatched`: before the first request the call is refused
(`ERR_REFUSED`), and after a redirect it fails (`ERR_EXECUTION_FAILED`). Server URLs come
from the document and are untrusted, and context chooses destinations too: `server.baseUrl`
replaces the effective servers of any binding, and a server variable without `enum` takes
any value context supplies, inserted as written (OA31-089), so in
`https://{tenant}.api.example` the value `evil.test/x` names the host `evil.test`. A host
that passes on context it does not trust restricts destinations in its transport, as the
kinds' security considerations advise ("Context chooses destinations", section 13).
`Options.caller_base_url = false` removes the caller's base URL and nothing else: a
context naming one is refused (`caller-base-url-refused`), no challenge offers one, a
server only one could stand for, such as a relative server URL with no `location`, refuses
(`server-needs-base-url`), and a target whose every server names a scheme other than
`http` or `https` is excluded; a free server variable still names any host, so the
transport check stays. Credentials stay keyed by the destination's canonical origin, so none reaches
such a destination unless the caller supplied it for that origin.

**Evidence.** The portable record carries no status: a final non-2xx that no `failure`
maps ends as `openbindings.openapi.status` without data. A host that needs the status, the
hops, or whether anything was sent records them in its transport: `execute` is called
once for the first request and once for each redirect followed, and each `Outcome` carries
`status()`, `dispatch()` and `replay_assurance()`; the last outcome recorded is the final
response's. To tell concurrent calls apart, bind a recording transport to each with
`share`.

**Diagnostics.** Keep `call.control()` and read `control.diagnostic()` after the terminal.
When the adapter has a reason for failure, the returned error's `Display` gives the full
sentence for people. A context challenge carries its own portable data. Cancellation and
an absent binding have no adapter diagnostic.

The adapter uses the project's [informative refusal classes](https://github.com/openbindings/spec/blob/d472be80e4d48c2e91e02ab6a1f3135ade236bf2/binding-specs/openapi-3.1/realization.md#refusal-classes).
These classes and the response diagnostics are for the host. They do not appear in the
portable error frame.

A host's OpenAPI module can downcast the error to `OpenApiDiagnostic`. Its `refusal()`
gives the refusal code, `class()` gives the refusal class when known, and `limit()`
names a bound that stopped the call. The error's `source()` gives the structured client
diagnostic when the transport or redirect step supplied one. The diagnostic names DNS
resolution failure, connection refusal or TLS establishment failure when the native
client identifies the cause. Other connect-stage failures share one sentence.

For an unmapped status or an unreadable final response, `response()` gives the
response facts. For a successful response, `OpenApiDiagnostic::response_reason()`
distinguishes malformed JSON (`malformed-json`), a mismatch with declared media
(`response-media-mismatch`), and a type the description does not declare for that status
(`response-media-undeclared`). It also says why an `output` or `failure` expression gave no
result (`expression-failed`, `expression-limit` or `expression-declined`). A complete redirect
at the redirect limit also supplies its response.

- `status()` gives the final status. `origin()` names the canonical origin the
  request reached, including after a redirect. A 407 comes from the proxy.
- `retry_after()` keeps the field value as received, joining repeated lines with
  `, ` in delivery order.
- `content()` gives the first `Options.diagnostic_content_bytes` bytes of delivered
  content, up to 1,024 bytes by default. `content_length()` gives its size before
  truncation. A 204, a 304 or a response to HEAD gives `None`. For other responses,
  zero delivered bytes give an empty excerpt and length zero, even with
  `Content-Encoding`. Nonempty content still in a coding the host did not remove gives `None`.
- `redirect_origin()` identifies the origin that would have received a query
  credential when that stopped a redirect. A stopped redirect with userinfo, a backslash
  or an unsupported scheme identifies the cause and gives the destination origin when it
  has a tuple origin. The origin omits userinfo, path, query and fragment.

A response can echo a request credential in its headers or body. Redact the typed facts
before logging or sharing them (§13). A reason can also quote received information, such
as a Content-Type or a redirect scheme. `OpenApiDiagnostic::message_spans()` covers its
displayed sentence in order. `Refusal::message_spans()` covers `Refusal::message()`, which
starts after the code and its separator in the refusal's Display. Copy each
`MessageSpan::Fixed` verbatim and apply the host's masking of sent header, cookie and
query values to each `MessageSpan::Value { start, end }`. The offsets index UTF-8 bytes
in the original sentence. For example, a sent value of `userinfo` stays masked in a
received scheme while the fixed words `Location contains userinfo` remain readable.
Apply whole-message masking when downcasting fails, the spans are absent, or a span is
unrecognized. When the adapter quotes native client error text, it marks that text as a
value. Search the whole message for credential material even when spans
are available. Redact response facts separately (§14).

A `CONTEXT_REQUIRED` after credentials were supplied means the server rejected
them only when the transport was entered and the first request met a 401; with no request
recorded, nothing was sent and the challenge comes from selection, such as two satisfied
alternatives.

**Challenges.** A `CONTEXT_REQUIRED` error's data is the context interface's
`{message, schema}`, the schema describing the whole context object for the next attempt
([context](#context)). Answer it with a new invocation carrying that context; the adapter
keeps nothing between attempts. A preflight (`BindingInvokerExt::preflight`) reads no
input and sends nothing: from the binding and the context alone it returns the server or
credential challenge a call would meet, `None` when the call needs neither, or
`ERR_REFUSED` when it can tell that every call of the binding with that context is refused.
A call may still refuse its input before any challenge, and only the call meets a 401.

A preflight also has the client prepare a member map's constants, in every slot, with the
server and credentials the context settles. That includes a form body in the 3.x kinds. The
client does not write a Swagger 2.0 form, whose constants are checked as those of other
parameters are. It refuses a constant the client cannot write,
as every call does, even while a server or a credential is still to be chosen. A required
parameter that the input gives has a stand-in, which is never sent and never refused.

It can still be ready, or give a challenge, where every call is refused, as when:

- an `input` expression makes the value, which only a call evaluates;
- a required body's media declarations are unusable, or the client can read none of them;
- a required parameter from the input is also an API key, or its style takes no plain text, so
  the client stops there, before a constant it would refuse;
- the context's credential has the right type but cannot be written, which the input may replace.
  A credential of the wrong type is refused, even where the input would replace it;
- a constant path value is `.` or `..` and the path also takes a value from the input;
- a constant passes one of the client's limits, alone or beside a value from the input or a
  credential.

A host can call `OpenApi::preflight_details(&request, &cancellation)` for the same
input-independent decision and inspect a refusal's code and message.

**Refusals.** A call refused before any request ends with `ERR_REFUSED` and no data, the
portable record (K5). Read the reason from the invocation's diagnostic. Its sentence
is the message held by `Refusal`. The refusal's `code()` gives the specific reason.
A target this implementation has no profile for refuses with the reason a pull gives for leaving it
out, and says what the pull's report says ([reports](#reports)); a source the adapter cannot
prepare refuses with its source check code, such as `source-limit`, and the check's message.
The table lists the refusal codes and the facts each message explains.
`class()` gives the refusal class when known.

| Code | What the message names |
| --- | --- |
| `additional-method-reserved` | A token belonging to a fixed Path Item field (OA32-013) |
| `additional-method-excluded` | The excluded CONNECT method (OA32-013) |
| `additional-operation-unusable` | An additional method whose declaration is not an Operation Object |
| `ambiguous-path-item-merge` | A shared additional method and both declarations |
| `base-url-invalid` | That context `server.baseUrl` is not an absolute `http` or `https` URL without userinfo, query or fragment (OA31-088) |
| `binding-data-invalid` | The binding data's member at fault and what the kind admits there (OA31-024), or a member map this implementation cannot read |
| `body-required-absent` | That the required request body is not given (OA31-055) |
| `body-undeclared` | That a body, or a member map's constant body, is given for an operation declaring none (OA31-055) |
| `body-unsendable` | Where the body or the form member at fault is in the input value, the media type, and the one cause: a JSON type the row does not admit (OA31-073), text the charset cannot carry (OA31-074), a string that is not canonical Base64, a string with an unpaired surrogate (OA31-053), a form member's schema or Encoding Object the client refuses, a client limit and its bound, or a supplied Swagger 2.0 body property its schema proves `readOnly`, which is refused, never silently discarded |
| `caller-base-url-refused` | That this host accepts no base URL of the caller's own |
| `challenge-limit` | That the challenge the call needs does not fit within `Options.result_bytes` |
| `context-credentials-invalid` | What context `credentials` must be (OA31-126, OA31-127) |
| `context-limit` | The host's `Options.context_bytes` |
| `context-security-invalid` | What context `security` must be (OA31-126, OA31-127) |
| `context-server-invalid` | What context `server` must be (OA31-126, OA31-127) |
| `credential-absent` | The security scheme context holds no credential for |
| `credential-collision` | Conflicting values for credentials that supply one field (OA31-098) |
| `credential-form-invalid` | The security scheme and what its credential must be (OA31-101, OA31-127) |
| `credential-unsendable` | The security scheme and why its credential cannot be sent (OA31-101), with the Swagger 2.0 query parameter that an empty key cannot supply (OA20-024) |
| `credentials-origin-invalid` | Which entry of context `credentials` has a key that is not a canonical origin (OA31-129), without the key |
| `description-limit` | The Swagger 2.0 body schema whose reading needs more work than `limits.schema_fact_work`, before any request |
| `expression-declined` | The binding member whose expression the evaluator declines, and why (OA31-052) |
| `expression-failed` | The binding member whose expression failed (OA31-052) |
| `expression-limit` | The binding member whose expression needs more steps, nesting or memory than the evaluator allows (OA31-052) |
| `file-name-unsendable` | The form member whose given file name cannot be sent, and why: no part to name, a request that is not `multipart/form-data`, a list that does not match the member's items, or characters the name cannot hold (OA31-082, OA31-136) |
| `header-parameter-repeated` | The header parameter given twice under names equal ignoring case (OA31-053) |
| `array-format-required` | The missing choice and the binding entry that supplies it (OA31-059) |
| `array-format-unusable` | The binding field whose array format cannot carry its declared shape |
| `input-duplicate-name` | That an object of the input repeats a member name |
| `input-limit` | The client's `limits.document_bytes` and `limits.nodes` |
| `input-not-object` | That the binding's member map takes an object, and the input is not one (OA31-044) |
| `input-not-native` | The input member, by JSON Pointer, that is not the native request's shape (OA31-053) |
| `media-unmatched` | The binding's `media` and the declared keys it matches none of (OA31-033), or that no request body is declared |
| `member-map-unusable` | The member map slot naming an undeclared parameter, a `body` slot without a request body, a `filename` slot where the request is not `multipart/form-data` (OA31-054), or the required parameter or body it has no slot for (OA31-055) |
| `parameter-declaration-unusable` | The unresolved Swagger 2.0 request schema reference needed to check supplied members for `readOnly`; it proves no violation |
| `parameter-limit` | How many parameters the request names, and `limits.reference_steps` |
| `parameter-required-absent` | The required parameter given no value, or given an empty object, which sends nothing under a style (OA31-055, OA31-061) |
| `parameter-undeclared` | The parameter the operation does not declare in that location, and the ones it declares (OA31-053) |
| `parameter-unsendable` | The parameter whose value cannot be sent and the rule (OA20-031, OA31-059, OA31-063, OA31-067, OA31-071, OA31-072, OA31-074, OA31-108, OA31-109) |
| `parameter-value-unsendable` | The parameter by `in` and name, with header names as declared, and the rule or limit and its bound. For a nested object member with no serialization under a style, the message names that member (OA31-059). Under the Swagger 2.0 preview, an empty query value without `allowEmptyValue: true` and where it is in the input |
| `part-media-unmatched` | The binding's `partMedia` or `querystringPartMedia` entry names no applicable form member or chooses a type outside the declared `contentType` (OA31-078), or `querystringPartMedia` stands beside an operation without a whole-query form (OA32-014) |
| `path-concrete-collision` | The template, the concrete Paths key that wins and the parameter to change (OA31-092) |
| `path-dot-segment` | The template whose expansion makes a dot segment and the parameter to change (OA31-068) |
| `path-segment-empty` | The path parameter whose expansion is empty (OA31-068) |
| `querystring-encoded-unmatched` | The binding's `querystringEncoded` stands beside an operation without a whole query of text or Base64 content (OA32-014) |
| `request-body-dialect-unsupported` | The adapter cannot inspect this form schema dialect |
| `request-body-dialect-unusable` | A misplaced form schema dialect declaration (OA31-079) |
| `response-media-unmatched` | The selected `responseMedia` matches no applicable 2xx content key (OA31-105) |
| `request-media-unchosen` | The binding's `media` or the declarations, and the declared keys (OA31-033, OA31-035) |
| `request-media-unimplemented` | The media type the client cannot read |
| `request-unbuildable` | What the client reports, and the setting that would admit the request |
| `security-unusable` | Why no alternative is usable at the destination (OA31-098, OA31-102) |
| `second-input` | The call received a second input value (OA31-037) |
| `server-needs-base-url` | That the server has no base a request can be sent from, and this host accepts no base URL (OA31-130) |
| `server-scheme-excluded` | That every effective server's scheme is neither `http` nor `https` (OA31-093) |
| `server-unusable` | The server context names and why it cannot be used |
| `server-url-unsendable` | The server whose URL with the chosen variables cannot be sent (OA31-091, OA31-093) |
| `server-variables-unadmitted` | The server URL as declared and the variable whose value its `enum` excludes, with the values it allows, or the variables a server declares; with several servers, the first one's reason (OA31-089) |
| `target-absent` | The binding's path and its method or additional method, or the Path Item reference that does not lead to one |
| `path-item-resource-missing` | The binding's path and the resource the Path Item needs |
| `target-unserialized` | That the target the client built is one the URL parser would change (OA31-091) |
| `trace-unsendable` | That a TRACE request carries no content or credential, with the alternative elected (OA31-109) |
| `transport-refused` | The transport declined the first request and the client's diagnostic when available |
| `unsupported-kind` | The binding's source kind |

A message names only what the document or binding declares, bounds and counts, and JSON
Pointers into the input value: never a value the caller supplied as input, context or
credentials. The diagnostic also explains a second input or a transport refusal. A source
check (`SourceCheckerExt`) reports why a source is refused, and a pull why each target is
not offered, with `openbindings.openapi.*` codes.

**Limits.** The defaults a host should review, all set through `Options`:

| Setting | Default | Bounds | Past it |
| --- | --- | --- | --- |
| `document_json_limits` | None | Explicit SDK JSON limits for checked entries and pull results. Its byte and node limits also replace `limits.document_bytes` and `limits.nodes` when reading descriptions. | The source or pull is refused |
| `source_bytes` | 16 MiB | Encoded source data, its document included | `source-limit`; a call is refused |
| `limits.document_bytes` | 8 MiB | The entry document, below `source_bytes`; each header or cookie parameter's text; and a call's values together, as the client takes them: each parameter's name and text, the media type, a JSON body's text or each multipart field's name and value, the `Accept` line, the base URL, and each credential's scheme name, value and origin | `document-limit`; a call is refused (`input-limit`; see below) |
| `limits.operations` | 20,000 | Operations in one document | the source is refused |
| `limits.depth` | 128 | Nesting of a document, of JSON response content, and of JSON written into form content | the source is refused; a response cannot become a value (`openbindings.openapi.response`); a call is refused |
| `limits.nodes` | 500,000 | JSON values in a document, in JSON response content or one record or event of it, and in a call's values together, as the client takes them | the source is refused; a response cannot become a value (`openbindings.openapi.response`); a call is refused (`input-limit`) |
| `result_bytes` | 8 MiB | Retained analysis, a pull's additions, separately its report, separately what authored member maps copy, and each challenge | `result-limit`, `pull-result-limit`, `pull-report-limit`; a challenge that does not fit refuses the call, or fails it after a 401 |
| `context_bytes` | 64 KiB | One attempt's encoded context | the call is refused |
| `limits.target_bytes` | 64 KiB | One request target, each path or query parameter's text, and the expansions of one server URL declared several times | the call is refused |
| `limits.headers` | 256 | Request and retained response header lines | the call is refused or fails |
| `limits.body_bytes` | 4 MiB | A request body, form content as it is written included, with a multipart body's boundary lines and part headers, and a delivered response body, or one record or event of a response [read as it arrives](#records-and-events) | a request is refused before any challenge; a response whose content is read fails as `ERR_EXECUTION_FAILED`, as a dropped connection does |
| `limits.stream_bytes` | None (`usize::MAX`) | All the octets of a response read one record or event at a time as it arrives, separately as received and after decoding its content codings | the call fails as `ERR_EXECUTION_FAILED` after the values before it |
| `limits.form_parts` | 1,024 | Emitted form pairs or multipart parts, including each part's headers | the call is refused |
| `limits.form_metadata_bytes` | 64 KiB | Each multipart part's name, media type and a binary part's `filename`, together, and separately the fields' names with them; and each part's declared `contentType` as written, before the spaces around it are trimmed | the call is refused |
| `limits.form_work` | 500,000 | The client's work taking, planning, scanning and writing a multipart body: about one unit for each field, part, style piece and Encoding header read, and one for each 4,096 octets of each piece in each of at least three passes; the Encoding headers it resolves also count against `limits.descriptor_work` | the call is refused |
| `limits.schema_fact_work` | 500,000 | The steps the adapter takes to read one form body's schema, and separately the client's work reading a form's schemas in one call. In OpenAPI 3.2 both count compiling each `patternProperties` pattern and matching member names. The adapter reads them to learn whether a string is encoded text, where its media type is a sequence or nested content. Where that passes the limit, a pull leaves out the sequence field, or a form that requires it, and a call that gives such a string is refused. A pattern with a lookaround or a backreference refuses the call whatever this limit is. Under Swagger 2.0 it also bounds the adapter's pre-dispatch `readOnly` check of a body's supplied properties | `description-limit`; a call is refused |
| `limits.boundary_attempts` | 16 | The boundaries the client tries for a multipart body, each one its parts must not hold | the call is refused |
| `limits.redirects` | 20 | Redirects followed in one call, never more than 20 | the call fails as `ERR_EXECUTION_FAILED` |
| `graph_limits.resources` | 256 | Supplied resources | `resource-admission` |

A call's values count together against `limits.document_bytes` and `limits.nodes`, as the
client counts every value it takes. The adapter sums the input's values, the media type
and the `Accept` line before it reads context, and refuses past either limit before any
challenge (`input-limit`); it adds the base URL once the server is elected, and before it
asks for a credential or gives the client one, what the client counts of each credential:
its scheme name, the origin it is released to and any value context already holds for it,
for the alternative asked for or elected or, when a challenge offers several, the least any
of them adds. A preflight sums a member map's constants, the `Accept` line, the base URL
and the credentials the same way. Values an answer supplies can still pass a limit on the
next attempt: a base URL or server variables context names, and a credential value, each
refused then as `input-limit`. Those values did not exist before the challenge, so no
earlier refusal could know them, and the adapter reserves no room for them, which would
refuse calls the client sends. The challenge a first request's 401 completes with is not held to
these totals: an answer past them is refused when the next attempt is built.

## Roles and kinds

The kinds are defined by this project for its own use. They are not a published binding
standard, and this package does not implement a published OpenAPI binding specification.
Their meaning follows the project's candidate `openbindings.openapi-3.1@1` kind as
decided so far; until that is published, they keep private labels. The earlier private
labels `local.openapi-json-probe.r1`, `local.openapi30-json-probe.r1`,
`local.openapi-3.1.r2`, `local.openapi-3.0.r2` and the unreleased `local.openapi-3.2.r3`
are retired: their meaning stays frozen, they are never reused, and every role refuses them before any work, exactly as it
refuses any other unknown kind: a call refuses with `ERR_REFUSED` before reading its
input, a check rejects with `openbindings.openapi.unsupported-kind`, and a description
or a pull fails with the native code `unsupported-kind`.

| Role | Trait | What it does here |
| --- | --- | --- |
| Kind description | `KindDescriptor` | Lists the supported kinds and describes each: its overview, the schemas of its source data and binding data, and what its check, pull and call do. Nothing it describes executes anything the data names. |
| Kind description (`checkSource`) | `SourceChecker` | Analyzes a proposed source as a pull or a call would and returns the entry unchanged, or rejects it with a code. Neither kind completes its data, so nothing is fetched or filled in. |
| Source pull | `SourcePuller` | Proposes one operation and one binding for each operation it can represent, and reports the source's existing bindings and what it left out. |
| Binding invocation | `BindingInvoker`, `CanActOnKind` | Sends one HTTP request for one binding, plus the redirects it follows, through the host's transport. |

`OpenApi::default()` describes, checks and pulls, and needs no transport. Bind
application-owned execution with `OpenApi::with_transport` to invoke, or bind another
transport over the same analysis with `OpenApi::share`. Listing and
description claim `openbindings.binding-invoker.invokeBinding` exactly when a transport is
bound, and `CanActOnKind::can_act_on` agrees: true for the supported kinds only then.
Preflight runs admission, source preparation, the checks of a member map's constants that
need no input, context reading, server election and security selection without input or a
request, and predicts the challenge or refusal they give ([its limits](#embedding)). A
required body whose media type only the binding's `media` can choose is refused as a call
that supplies the body is.

Call the roles through the SDK's checked extensions: `KindDescriptorExt`,
`SourceCheckerExt`, `SourcePullerExt` and `BindingInvokerExt`. For operation-name
selection, use `DefaultOperationInvoker::new(provider)`. This provider implements
`CanActOnKind`. To check an operation value, prepare the operation's input or output
schema with an evaluator and `ExternalSchemas`, then evaluate each value explicitly.
A successful call alone establishes no schema verdict. Requests own a `ConformantDocument`; a document saved and reloaded must pass
`Document::validate` again. The native error of description, checking and pull is
`openbindings_openapi::Error`, whose `kind()` and `code()` name the refusal without
repeating any source value. OpenBindings and the published interfaces do not depend on OpenAPI.

The three kinds use the edition selected by the source. The source kind must match the
description's edition, including when reusing a prepared source. A mismatch is rejected
with `unqualified-description`, which names the source's label and, when the document
declares another supported edition, that edition's kind. Nothing is migrated automatically. Patch-family admission
is not a claim of testing every patch or every capability. Shared-subset 3.0.0/3.0.3
smoke cases complement the main 3.0.4 fixtures. Local non-`Send` hosts work on Wasm;
native hosts retain `Send` when their futures and captured state are `Send`.

## Kind contract

The local 2.0, 3.0, 3.1 and 3.2 kinds use the corresponding kind texts and
conformance corpora at the revision recorded in the [2.0](tests/fixtures/conformance-20/PROVENANCE.md),
[3.0](tests/fixtures/conformance-30/PROVENANCE.md),
[3.1](tests/fixtures/conformance/PROVENANCE.md) and
[3.2](tests/fixtures/conformance-32/PROVENANCE.md) fixture inventories.
The coverage files below record the implementation's edition-specific results.

Where the kinds allow something this implementation does not handle yet, it refuses before
any request, and each part below says what it refuses for now; the kinds allow any refusal
before the first request. Some rules need client changes to apply in full; see
[what waits on the client](#what-waits-on-the-client).

The candidate's conformance corpus runs as a test, `tests/conformance.rs`, through the
SDK's binding invoker with a scripted transport, and the 2.0, 3.0 and 3.2 kinds' delta corpora run
beside it. A profile refusal is one before any request where the kinds send one or reach another
outcome. The test keeps these totals current and checks each recorded difference.
the 3.1 corpus's 741 vectors give 727 passes and 9 refusals, with 5 known differences,
the 3.2 delta corpus's 394 vectors give 384 passes and 10 refusals,
the 3.0 delta corpus's 112 vectors give 112 passes and 0 refusals,
and the 2.0 delta corpus's 318 vectors give 318 passes and 0 refusals.
Each is a whole corpus of the specification commit that its `PROVENANCE.md` names. Every vector that
does not pass is listed with its reason in
`tests/fixtures/conformance/COVERAGE.txt` for 3.1, and in the `conformance-20/`, `conformance-30/`
and `conformance-32/` folders beside it for the other editions.
A vector that ends in a challenge passes only when a strict answer, holding exactly what
the challenge's schema requires, proceeds: it is not refused, and its request goes to the
destination the answer names, carrying the credentials it supplies. The replay reads each refusal diagnostic from the call that
produced the frames. It checks the refusal class against the vector when the adapter
can identify it. All five classes reach the host.

### Source data

```json
{
  "kind": "local.openapi-3.1.r3",
  "data": {
    "document": {"openapi": "3.1.2", "info": {"title": "Parcels", "version": "1"}, "paths": {}},
    "location": "https://descriptions.example/api.json"
  }
}
```

`data` is an object with `document`, `location` or both. It is closed: any other member
makes the data not valid under the kind, except members whose names begin with `x-`,
which carry no meaning.

- `document` is the entry document, embedded either as a JSON object or as a string of
  JSON or YAML text. An embedded object reaches the client as that member's own exact JSON text,
  never a re-serialization, so its numbers keep their exact values, including integers
  beyond JavaScript's exact range. A string is read as its decoded text.
- `location` is an absolute URI with no fragment and no userinfo: the entry document's
  retrieval URI and the base for its relative references and relative server URLs. Beside
  a document it is never dereferenced. With `location` alone, the host provides the original
  bytes in `Options.location_documents`, keyed by the source's URI as written (OA31-016).
  A source with no supplied entry document is refused
  (`openbindings.openapi.document-retrieval-unimplemented`). `Options.resources` supplies
  referenced resources.

The client reads a YAML scalar key as its text, so `200:` names the key `"200"`. A plain,
untagged `<<` mapping key fails the load gate (OA31-012, OA30-008). The diagnostic names the
line and JSON Pointer and asks the author to expand the merge or quote `"<<"`. An embedded
entry with this key is invalid (`openbindings.openapi.yaml-merge-key`). A host-supplied
entry for `location` that fails the gate is unusable (`openbindings.openapi.location-document-unusable`).

For a `location`-only source, a first request may go to the origin of `location` as written,
or to a destination the caller supplies at `server.baseUrl` or names by an absolute declared
`server.url` and all its authority variables (OA31-094). A relative server from a different
origin needs `server.baseUrl`. Embedded documents use their own servers as written.

A member the kinds do not define (`openbindings.openapi.undefined-member`), a `document`
that is neither an object nor a string, or a `location` that is not an absolute URI (a
scheme and no fragment, RFC 3986 section 4.3) or that holds userinfo (section 3.2.1) is
invalid source data (OA31-010), and so is an object with neither `document` nor
`location`. Absent data is not a source of either kind. A conformant document never
carries data that repeats a member name or holds an unpaired surrogate escape; a source
check refuses such proposed data as invalid. Another absolute URI the client cannot use as
a document identity is refused as unsupported. Each rejection's message says what is
wrong and what to change, such as the kind to use for a description of another OpenAPI
line. The kind descriptor describes the supported entry forms and who supplies their bytes.

Put additional `ResourceInput` values in `Options.resources`; a resource supplied for a
URI counts as a reading of it. Saving an OBI preserves its source; independent cold reload
must re-supply external resources at the same identities. Untyped fragments also need the
client's explicit `ResourceLayout` interpretation roots. That is a supplied-resource
admission choice in this implementation, not a required mechanism of the kinds. The OBI
does not embed the whole resource graph. A server a referenced resource declares is live
input, as [servers](#servers) describes.

A host that knows such a resource's layout supplies it with the bytes. For example, a 3.1
entry document can mount a Path Item with `{"$ref": "pieces/part.json#/item"}`, where
`part.json` is a bare JSON file that holds the Path Item under its member `item` and says
nothing of its own layout. The host supplies that file as
`ResourceInput::at(uri, bytes)?.layout(ResourceLayout::new().protocol("/item", ReferenceKind::PathItem, Edition::OpenApi31))`.
The reference's fragment `#/item` is a JSON Pointer fragment, so the root is that pointer
without the `#`, `/item`, with the kind and edition the reference gives the object. A
pointer fragment is in URI form (RFC 6901 section 6), so percent-encoding in it counts. A
reference ending `#/Shared%20Item` would identify the member `Shared Item`, whose root is
`/Shared Item`. Payload in `part.json` that no root lists stays inert. `ReferenceKind`
and `Edition` come from the pinned client's `graph` and `inspect` modules, and this crate
re-exports only `ResourceLayout`.

The adapter's own inference is narrower. When a resource's local references name an
object outside the usual places, the adapter gives that object the kind those references
give it (OA31-020). Only the entry document's reference names `item`, so `part.json`
carries no such evidence. Without the
layout above, a call through that reference is refused before any request. Each pass of this
inference costs the size of all documents, counted against `result_bytes`. A login in an
object that no pass reached disables only its alternatives (`security-unimplemented`).

A host that followed redirects to read a description resource supplies the final
response's bytes at the URI it finally retrieved, with the URI it requested and any hops
it observed as aliases: `ResourceInput::at(&final_uri, bytes)?.aliases([requested])?`,
where `final_uri` and `requested` are `String`s and `bytes` is a `Vec<u8>`.
References find the resource at the requested URI. Its relative server URLs resolve
against the final URI (OA31-090), still under the live-input rule, and so do a relative
`$self` and, when it declares no `$self`, its relative `$ref`. Aliases grant no
authority. Two OpenAPI 3.2 documents whose `$self` gives one URI are both kept, and only what
another document refers to by that URI is refused (OA32-010). The adapter does not fetch a description resource or follow its redirects
to admit it, so a host that does not supply the final bytes, or supplies them without
the alias, leaves the reference unresolved. This covers only admission, and the adapter
can still follow redirects when it invokes a service. The client refuses an alias another
supplied resource or the entry's `location` already stands for (`resource-admission`).

### Binding data

A binding's data names an exact Paths key and a lowercase Path Item method key, and may
add the request media, member maps and response keys:

```json
{
  "path": "/parcels/{parcelId}",
  "method": "put",
  "media": "application/merge-patch+json",
  "input": {"path": {"parcelId": "id"}, "body": "changes"},
  "output": {"body": "parcel", "header": {"ETag": "etag"}},
  "failure": ["404"]
}
```

| Member | Value | Meaning |
| --- | --- | --- |
| `path` | A string starting with `/` | An exact key of the entry document's Paths Object |
| `method` | `get`, `put`, `post`, `delete`, `options`, `head`, `patch` or `trace` | The Path Item field holding the target |
| `media` | A concrete media type, not a range, with no CR, LF or `boundary` parameter | The request content's media type, when the declarations do not decide it ([request media](#request-media)) |
| `partMedia` | An object of concrete media types with no `*`, CR or LF, keyed by exact form member name | Selects one type for a named multipart or URL-encoded member of a form body whose declared list or range needs a choice (OA31-024, OA31-078). Under 3.2 an entry is also a position, `"0"` or `"*"`, where the declaration gives `prefixEncoding` or `itemEncoding` (OA32-042), and a member or part with nested content takes an object of `media`, `partMedia` and `arrayFormat` (OA32-030) |
| `querystringEncoded` | `true`, in 3.2 | Sends a whole query of text or Base64 content as it is, because it is already percent-encoded ([3.2 requests](#openapi-32-request-representations), OA32-014) |
| `querystringPartMedia` | In 3.2, an object like `partMedia` | Selects those types for the members of a form that is the whole query (OA32-014) |
| `arrayFormat` | An object keyed by location, then exact field name | Selects `brackets`, `indices`, `repeat` or `comma` for undefined query or form shapes. Locations are `query`, `body` and, in 3.2, `querystring` (OA31-059) |
| `responseMedia` | A concrete media type with no `*`, CR, LF or `q` parameter | Selects the representation of final 2xx content (OA31-024, OA31-105, OA31-117) |
| `responseRecords` | `true`, in every kind but 3.2 | Gives one value for each record or event of a final 2xx, as it arrives ([records and events](#records-and-events), OA31-137) |
| `input` | A member map, or a JSONata string | How the operation's input becomes the native request ([the native request](#the-native-request)) |
| `output` | A member map, or a JSONata string | How a final 2xx becomes the output value ([outcomes](#outcomes)) |
| `failure` | Distinct response keys for 3xx, 4xx or 5xx (`"404"`, `"4XX"`), or a JSONata string | Which final non-2xx responses become output values ([outcomes](#outcomes)) |

The data is closed: any other member makes it not valid under the kind, so a misspelled
`faliure` refuses rather than being ignored. Members whose names begin with `x-` carry no
meaning. An `output` member map holds only `body` and `header`; its field names are tokens,
none repeated ignoring case, and no output member is named twice. A `failure` key for a
1xx or 2xx status, or one listed twice, is not valid. Mounted paths identify callable
operations. Component pointers, `operationId`, and generated operation keys do not;
[pull](#pull-and-scope) states how keys are generated.

A call refuses binding data that is not valid under the kind, the syntax of its
[JSONata expressions](#jsonata-expressions) included, before it reads its input or prepares
the source.

### The native request

Without `input`, the operation's input value is the native request: an object whose
optional members are the request's parts. Parameters are keyed by name within their
OpenAPI location, so the same name in two locations stays distinct.

```json
{"path":{"parcelId":"box-7"},"query":{"parcelId":"alias-9"}}
```

```json
{"body":{"tracking":9007199254740993,"label":"雪"}}
```

With `input` as an object, the member map, the native request's shape holds, in place of
each value, the name of the top-level input member that supplies it:

```json
{"path": {"parcelId": "id"}, "query": {"view": {"const": "full"}}, "body": "*"}
```

- A slot whose member is absent from the input is omitted; a member present as `null`
  supplies `null`. One member may supply several slots.
- A map may take a part of the input. A member that no slot takes is ignored, whatever its
  value, as a JSONata expression that does not read it ignores it. It is never forwarded.
- `{"const": <value>}` supplies a literal, sent as if it were supplied.
- A `body` slot of `"*"` supplies the object of the input's members that no other slot names,
  `{}` included, whenever the input is an object.
- A member map refuses a supplied non-object. With no input value it takes only constants.
- `input_members(binding_data)` gives the set of names a map takes and the `rest` flag, so a
  tool can show an author which declared members a binding leaves out. That is advice:
  leaving one out makes neither the binding nor a call unusable. A native input or string
  expression gives no report.
- A slot naming a parameter the target does not declare in that location, a `body` slot
  for a target without a request body, a `filename` slot where the request is not sent as
  `multipart/form-data`, a `partHeaders` slot where it is not `multipart/*` (OA32-043), two `header` slots equal ignoring ASCII case, a map
  with no slot for a required parameter, or one with no `body` slot for a required request
  body, make the binding unusable, and every call of it is refused before any request:
  a preflight refuses it too, and a pull's repair proposal must leave none of these.
- A literal is in every call, so one a call refuses (a header value it cannot carry, a
  `null` for a required parameter, a value for a parameter whose style OAS marks `n/a`,
  a body its media cannot carry) refuses every call, and a preflight refuses it too.
- The map computes nothing: no defaults, nesting or computation. Anything more is a
  [JSONata expression](#jsonata-expressions).

#### File names

`filename` in the native request names the files of a `multipart/form-data` body
(OA31-136). It is keyed by form member, so a member map takes a name from the input like this:

```json
{"path": "/files", "method": "post", "input": {"filename": {"file": "name"}, "body": "*"}}
```

The input `{"file": "AAE=", "name": "usage.csv"}` then sends the part `file` with
`filename="usage.csv"`. A name is a string, or for an array member an array of one string or
`null` per item. Without a name, or with `null`, a binary part goes with `filename="blob"` and
any other part with none. Under 3.2 a form given as an array takes one string for each item, keyed
by its position from `"0"`. A Swagger 2.0 form takes the same slot for its `type: file`
parameters, beside `formData` in place of `body` (OA20-029).

A name is sent as given, in UTF-8. A quotation mark or a backslash in it must already have a
backslash before it, and a control character cannot be sent. A name the form has no part for
refuses the call before any request, and so does one for a member serialized by `style`.

A pull that adds a binding says which members it sends as files, and gives the slot and the input
member that would name each (`file-name-not-given`). It adds neither, since the description has
no field for a file's name. A refresh of a binding you already have says nothing about names.

#### JSONata expressions

A string `input` is a JSONata expression whose result is the native request. This binding
data takes a flat order and sends a nested body:

```json
{"path": "/orders", "method": "post",
 "input": "{'body': {'item': {'sku': sku, 'count': count}, 'ship': {'to': {'city': city}}}}"}
```

For this operation input:

```json
{"sku": "A-1", "count": 2, "city": "Oslo"}
```

the request's JSON body is:

```json
{"item": {"sku": "A-1", "count": 2}, "ship": {"to": {"city": "Oslo"}}}
```

There is nothing to set up. The evaluator comes with the adapter on every target, and the
[`openbindings-jsonata`](https://github.com/openbindings/openapi/blob/main/crates/openbindings-jsonata/README.md) crate holds it.

| Member | The expression sees | Its result | An undefined result |
| --- | --- | --- | --- |
| `input` | `$`, the operation's input value | The native request | The native request `{}` |
| `output` | `$`, the value a final 2xx's content becomes, with `$status` and `$headers` | The output value | A success with no value |
| `failure` | The same of a final 3xx, 4xx or 5xx except 407, and except a 401 that asks for credentials (see Outcomes). `$` is undefined when its content cannot be read | The output value, `null` and `false` included | `openbindings.openapi.status` |

- An `output` that reads an event can call `$json(text)`, which gives the JSON value that
  `text` reads as (OA31-143): `data != '[DONE]' ? $json(data)` gives each event's JSON and no
  output for `[DONE]`. Text that is not JSON fails the expression. Without `$json` the text
  stays text.
- In a nested constructor, `$` is each item of a list in turn, so a list of one becomes its
  item. `$$` is the whole input value wherever it stands: `{'body': {'value': $$}}`.
- `$headers` holds the response view's headers under their lowercase names: repeated field
  lines joined with `, `, and `set-cookie`, `connection`, `keep-alive`, `transfer-encoding`,
  `te`, `trailer`, `upgrade`, `content-length`, `content-encoding` and every field
  `Connection` nominates left out. The expressions see nothing of the context, the
  credentials or the request.
- The syntax of all three is checked before the call reads its input. `input` is evaluated
  before any server or credential challenge, and a call it stops sends nothing.
- An `input` expression that fails, hits a limit or is declined refuses the call. An
  `output` or `failure` one ends it with `openbindings.openapi.response`, after the request
  was sent. The reason is `expression-failed`, `expression-limit` or `expression-declined`,
  and the message names the member. It never shows the value the expression read. A result
  that is undefined is no failure: the table above says what it means in each member.
- When the request an `input` expression makes cannot be sent, the message says what is
  wrong with that request and points to the expression.
- The operation's schemas apply to the operation's values: the input before the expression
  and the output after it.
- Each evaluation has fixed limits of steps, nesting and memory, which the evaluator's guide
  gives. An evaluation blocks its thread. A cancelled call ends before an evaluation starts
  or once it ends, not during it.
- **Numbers.** Numbers are IEEE 754 binary64, as in jsonata-js, and a number an expression
  copies keeps its exact JSON value (OA31-050). An integer binary64 cannot hold exactly
  fails the expression where arithmetic, a comparison or a cast to text reaches it, so
  `{'id': id}` over the `id` 9007199254740993 copies it and `'user-' & id` refuses the call
  with `expression-failed`. To compute with such a number, have the operation carry it as a
  string.
- On `wasm32-unknown-unknown` there is no clock, so `$now` and `$millis` are declined there.

What the request carries:

- `path`, `query`, `header` and `cookie` name declared parameters; `header` names compare
  ignoring ASCII case, the others exactly. An undeclared name or a parameter in another
  location refuses before any request, and so do two `header` members equal ignoring case.
- A string or member name holding an unpaired surrogate cannot be sent anywhere in the
  native request (OA31-053): a parameter value holding one refuses, and so does a body
  under any media type, `text/json`, whose content is the body's own JSON text, included.
- No schema of the description is evaluated: a value is neither validated against its
  parameter's declared type nor coerced, and a `default` supplies nothing, so a
  parameter's schema, typed or not, in any dialect, never decides whether a call can be
  made; it only decides what a pull can describe. The value's own JSON type decides how it
  is written. A string is its characters and a boolean is
  `true` or `false`. A number is written as the plain decimal numeral of its exact value:
  an optional `-`, digits, and a fraction only when the value is not an integer, with no
  trailing zeros and no exponent. `1e2` and `100.0` are written `100`, `1.50` is `1.5`,
  `1E-2` is `0.01` and `-0` is `0`. The text comes from the exact JSON token, never a
  binary float. A numeral longer than `limits.number_conversion_chars` (327 here, where the
  client's own default is 256) refuses before any request. The limit counts the characters of the
  expanded decimal numeral, not those of the JSON token. That count includes the
  numeral's `-` sign, its leading `0` when it has one, and its decimal point. A JSON body
  still carries its JSON text exactly.

  The default holds every number an expression can compute (OA31-050), of which `-5e-324` has
  the longest numeral. A host that must send a longer numeral, from a JSON number the caller
  writes, sets the limit to that numeral's length.

  Neither the binding invoker nor the operation invoker evaluates an operation's input or
  output schema, such as one a pull proposes. That schema remains the author's contract
  for each value. A caller can assess input before sending it and output after receiving
  it, and the rules here for representing and dispatching a value still apply.
- A path value whose text is empty cannot be sent, whether it fills its segment, as in
  `/files/{id}`, or only a part of it, as in `/files/{id}.json`: the path would name another
  resource (OA31-068). Nor can a templated path whose expansion, as the URL Standard
  serializes it, equals a concrete Paths key, since a request matches a concrete key
  first: with `/pets/{id}` and `/pets/mine` declared, `{"path": {"id": "mine"}}` refuses.
- A value may be a scalar, an array of scalars or an object of scalars, serialized by the
  parameter's `style` and `explode` with OAS's defaults: path `simple`, `label` and
  `matrix`; query `form`, `spaceDelimited`, `pipeDelimited` and `deepObject`; header
  `simple`; cookie `form`. Object members go in ascending order of their names' UTF-16
  code units, and each number is its canonical numeral, before the client serializes the
  value. An item or member value that is an array, an object or null, a scalar under
  `spaceDelimited` or `pipeDelimited`, which OAS's style table has no row for, and data
  holding its style's delimiter (a
  space under `spaceDelimited`, `|` under `pipeDelimited`, `[` or `]` in a `deepObject`
  member name, `.` in an exploded `label` item, `,` or `=` in a header's items or members)
  cannot be sent, and is refused before any challenge. The kinds
  define two `deepObject` cases that OAS 3.0 and 3.1 leave undefined (OA31-059). A scalar
  is sent as one `name=value` pair, and an object is sent as `name[member]=value` pairs
  whether `explode` is true, false or absent. An array under `deepObject`, and an array or
  object under exploded `spaceDelimited` or `pipeDelimited`, needs the binding's `arrayFormat`.
  OAS 3.2 admits only an object under `deepObject`, so there a primitive or an array, or such
  an item of a form member's array, cannot be sent (OA32-031).
  `deepObject` under a parameter name holding `[` or `]` serializes no value at all: a
  required such parameter makes the target unusable, and a value for an optional one
  refuses. A pull reports a
  target that requires a parameter with a bracketed name, which OA31-067 says cannot be
  sent, as `excluded` under `OA31-067` (`parameter-name-unusable`).
- `allowReserved` applies to query parameters only; elsewhere it changes nothing. Under
  it, a query value's reserved characters and valid percent-encoded triples pass
  unencoded, except `#`, `&`, `+`, `=`, `[`, `]` and `'`, which stay encoded, so
  `"/:%2F#&+[]%z~'"` is sent `/:%2F%23%26%2B%5B%5D%25z~%27`; names are always encoded.
  A `,` that passes cannot be sent in a `form` value that is not exploded, nor the
  delimiter's `%20` or `%7C` triple in a `spaceDelimited` or `pipeDelimited` value. The
  adapter encodes the kept characters itself before the client, which passes a valid
  triple, writes the value.
- A header parameter is one field line, never percent-encoded, whose value is visible
  US-ASCII, space and tab, with no leading or trailing space or tab. The first
  request supplies required `Accept-Encoding` and `Content-Length` fields. It sends
  `Content-Length: 0` without content. A caller-supplied parameter value for either
  field is `cannotBeSent` (OA31-104). OA31-108 handles connection, framing, `Host`
  and `Proxy-` fields. A required header parameter naming a field that OA31-108
  prohibits makes the target unusable. A required header parameter whose name is not a
  token cannot be sent (`cannotBeSent`, OA31-071). A declared `User-Agent` is sent as supplied.
- A supplied `Content-Encoding` is sent (OA31-104). Text, JSON and form content goes as it
  is under `identity` and is compressed under `gzip`; with any other value the request
  cannot be sent. Octets the caller supplies as Base64, empty content and no content are
  left alone under every value.
- A cookie parameter is one `name=value` pair of one scalar, its value percent-encoded as
  in a path, in one `Cookie` field in effective parameter order, then the elected
  alternative's cookie API keys. A value for a header parameter or header API key named
  `Cookie` goes first in that field as supplied. The name goes unchanged, and a required cookie whose
  name is not a token cannot be sent (`cookie-parameter-unusable`, class `cannotBeSent`,
  OA31-072).
- An absent `body` sends no content; `"body": null` sends JSON null. A `body` on an
  operation that declares no request body refuses.
- In the style branch, `null`, `[]` and `{}` are undefined (RFC 6570 section 2.3).
  Styles omit null items and members, leaving a collection of only nulls undefined.
  A null inside `deepObject`, inside a value written by `arrayFormat`, or beside an
  indexed item cannot be sent. Undefined values supply no parameter. The empty string
  sends `name=` in the query.
- A parameter with `content` is its value represented under its one media type: JSON as
  compact JSON text, including `null`, `[]` and `{}`, with sorted members and canonical
  numbers (OA31-063). `*/*` and `text/*` without parameters are read as `text/plain`,
  which represents a value as a
  string's characters or a number's or boolean's text. Text with no `charset` is sent as
  UTF-8 in a path or query, which carries its octets percent-encoded, and a non-ASCII
  string needs `charset=utf-8` in a header or cookie (ruling R3-7). Any other type takes a
  string in Base64 and sends its octets (OA31-073). The representation is
  percent-encoded once in a path, where it cannot
  be empty, `.` or `..`; takes the URL Standard's form serializer in a query, its name
  with it as one pair (a space `+`, `*` as written, `~` `%7E`, a line break `%0D%0A`;
  ruling R3-6. In 3.2 a line break goes as given, an LF as `%0A`, OA32-018); and goes as it is in a header, which
  then takes only visible US-ASCII, space and tab, or a cookie, which takes only
  cookie-octets. A required parameter with a form media type cannot be sent
  (`cannotBeSent`, OA31-063). Text in a charset other than UTF-8 or US-ASCII is
  `excluded` (OA31-074, OA31-132). Both refusals use `content-parameter-unusable`
  when the parameter is required. An optional parameter can be left out.
- In 3.2, `content` that is a sequence of items, such as JSON Lines, takes an array as a body
  does (OA32-041). A path or query carries its line breaks, and a header or cookie cannot, so
  only an empty array is sent there.
- Refused for now, before any request: a `content` media type with a `*` inside a name, such as
  `application/x*y` (`parameter-representation-unimplemented`); and a duplicate member name
  anywhere in the value.
  The kinds allow these refusals.
- Any other member refuses, including the earlier `parameters` wrapper.
- A required parameter that is absent or undefined, or a required request body that is
  absent, refuses before any challenge: no context could make that request sendable.

One invocation makes one request, from its first input value, or from no value when
input closes first. No value is the native request with nothing in it: no parameters and
no content, with the usual checks, so a required parameter or request body is still
required. Nothing is dispatched until input closes; a second value refuses before effects.

### Servers

The effective servers are the operation's, else the Path Item's, else the document's. An
Operation or Path Item `servers` that is absent or empty defers to the next level; only
the document's, absent or empty, means one server at `/`, against the entry document's
`location`, even when the empty list is declared in another document. One effective
server is used. The adapter substitutes and resolves the elected server URL itself and
gives the client its URL Standard serialization as the request's base URL.

- A relative server URL resolves against the `location` of the document that declares
  it, including one that a supplied variable value makes relative when the default is
  absolute. A relative server with no `location`, or one resolving to a URL that is not
  `http` or `https`, needs a base URL of the caller's own: the call asks for
  `server.baseUrl` alone.
- A variable takes the value supplied for it, else its `default`. A supplied value
  outside a declared `enum`, a non-string value, or a name the chosen server does not
  declare refuses before any request (`server-variables-unadmitted`), naming the variable
  and the values its `enum` allows, or the variables the server declares. A declared
  variable the URL does not use changes nothing.
- With several effective servers, the caller chooses one at context `server`. Swagger 2.0
  settles its own schemes instead ([preview](#swagger-20-preview)). Without a
  choice the result is a challenge whose `server` is titled `oneOf` branches: one for
  each declared server this implementation can use, in document order, titled by its URL
  as written, with the Server Object's `description` when it gives one, asking for that
  `server.url`; and a base URL of the caller's own. Each declared server's branch also
  offers `server.variables` (OA31-088, OA31-089): every variable its URL substitutes, a
  string with the declared `enum`, in document order, and `default`, optional, so a caller
  can choose a value rather than have the default sent unasked. Variables already supplied
  are asked for again as a constant, and only declarations that declare each of them,
  with a value their `enum` allows, are offered; when none does, the call refuses. Each
  branch, and its `variables`, is closed, as a `server` with another member, or a
  variable the server does not declare, is refused, so a caller merging an answer into
  the context it holds replaces `server` whole.

The context's `server` is an object with optional members:

```json
{"url": "https://{region}.api.example/v1", "variables": {"region": "eu"}}
```

- `url` names a declared server by its URL exactly as written. It is needed only when
  there are several effective servers, or for a server from a referenced resource on
  another origin. A `url` naming no effective server, which the current document may no
  longer declare, is asked for again with the declared URLs.
- `variables` is an object of string values keyed by variable name. It applies with one
  server too.
- `baseUrl`, an absolute `http` or `https` base URL of the caller's own with no userinfo,
  query or fragment, exclusive of the other two, replaces the effective servers. Its URL
  Standard serialization, less one trailing `/`, is where the path is appended, and its
  origin is the destination. A base URL in any other form, or beside `url` or
  `variables`, refuses before any request.

`url` names a declared server, but `variables` may still move its origin: a variable
without `enum` takes any supplied value as written (OA31-089), even one that names another
host, such as `evil.test/x` in `https://{tenant}.api.example`. `baseUrl` is the caller's
own destination: it replaces the effective servers of any binding. So a host that passes a
caller's context on lets the caller choose where the request goes, and restricts
destinations in its transport ("Context chooses destinations", the kinds' section 13).
`Options.caller_base_url = false` refuses base URLs only; it does not stop a variable from
naming another host ([embedding](#embedding)). A malformed choice refuses before
effects. Several declarations of one URL count once when their
variables are the same JSON value. An absent map counts as empty. Different variables
require `server.baseUrl`. A variable expansion with a dot segment or a second leading
slash on a relative path refuses before URL resolution (OA31-089). Refused or unusable
here, before any
request: a server URL with a query or fragment, one that does not reach an `http` or
`https` origin, one the URL Standard's parser rejects, a template variable without a
declaration, a declaration without a string `default`, an `enum` that holds a
non-string, and in the 3.1 kind one that is empty or omits the default. In the 3.0 kind an
`enum` limits only supplied values (OA30-021): empty, or without the default, it is no
defect, the default is inserted when nothing is supplied, and a supplied value is accepted
when the `enum` lists it or it equals the default. When the fixed text makes every
effective server unusable, pull excludes the operation under OA31-091. The
`openbindings.openapi.server-url-unusable` omission names each server and its cause.
An authored binding can call it with an explicit `server.baseUrl` (OA31-088).
When pull cannot establish whether variable values make a usable URL, it reports
`openbindings.openapi.server-profile-unimplemented` and names the server declaration.
Under the Swagger 2.0 kind, a `basePath` that does not start with `/`, such as the unrendered
`{{AppSubUrl}}/api/v1` of a template, or that holds `?`, `#` or a backslash, leaves every
operation out as `invalid` with
`openbindings.openapi.base-path-unusable`. Each omission has the same message and points
to `/basePath`, so a host can show the cause once. Braces elsewhere are text of the path,
since `basePath` has no templating (OA20-033). A `host` that is no host with an optional
port, an empty one among them, is left out as `openbindings.openapi.server-url-unusable`
(OA20-033), and an authored binding can still call it with an explicit `server.baseUrl`.
An exception applies when every one of them names a
scheme other than `http` or `https` as written. The kinds exclude such servers (OA31-132),
but a caller's `server.baseUrl` replaces the effective servers (OA31-088), so such an
operation is offered: a call with a base URL of the caller's own goes there, and one
without refuses (`server-scheme-excluded`), since it cannot be sent (OA31-093) and no case
of OA31-130 asks for one (the corpus's Q096). Only a host with `Options.caller_base_url =
false` leaves it outside the kind, and a pull then reports it `excluded` under `OA31-093`
(`openbindings.openapi.server-scheme-excluded`).

Pull offers a well-formed template with an unsendable default when substituting admitted
variable values gives a URL the adapter can send. A default expansion with a query or
fragment makes the server unusable (OA31-090). A call using an unsendable default names
the `server.variables` members that can replace defaults.

The target sent is the URL Standard's serialization of the URL built: lowercase scheme
and host, the default port dropped, IDNA A-labels, IPv4 and IPv6 in their one spelling.
So `HTTPS://API.Example.TEST/v1`, `https://api.example.test:443`, `http://127.1` and a
U-label host are sent in that one spelling. Only those may change: a server URL whose
path the parser would change, such as one holding a space or a dot segment, cannot be
sent, and neither can a target whose path or query the parser would still change. A binding selects its exact Paths key.
Pull offers equal template hierarchies under their respective names. Query pairs in
the key precede parameter pairs, and fragments are omitted. A literal query pair
supplies the parameter of the same name. The client encodes literal path characters
for the request target. Dot segments and backslashes still prevent dispatch. A Path Item
whose `$ref` chain holds a field that changes a request (a method, `parameters` or
`servers`) in two Path Items is unusable as a whole: every method it mounts, not only the
one repeated (`ambiguous-path-item-merge`). A Path Item's or an Operation's `parameters`
holding one parameter twice, by `name` and `in`, a header's name compared ignoring ASCII
case, is unusable, and so is every target whose effective parameters it gives (OA31-029,
`parameter-list-unusable`): a pull reports the target `excluded` under `OA31-029`, naming
the list and the parameter, and a call refuses. An Operation parameter replacing a Path Item one is no repetition.

A server declared in a resource obtained by reference, such as a Path Item another
document holds, is live input, whether the entry document is embedded or retrieved. It is
the destination only when it is at the origin of the source's `location` as written, or
when context names it: a `server.url` whose template begins with a literal scheme, with
every variable of its scheme and authority supplied. Otherwise the call asks for that
`server.url`, and those variables, or a base URL; a relative URL there, whose origin would
come from the resource's own location, needs a base URL, which the call asks for alone.
Servers of the entry document apply as written.

The destination origin is the origin of the server URL after election, variable
substitution and relative resolution, written as its canonical origin: the ASCII
serialization the URL Standard's parser gives (lowercase scheme and host, IDNA A-labels,
a bracketed IPv6 address, and no port when it is the scheme's default). So
`https://api.example.test:8443/v1/` has the destination `https://api.example.test:8443`.

Server URLs come from the document and are untrusted, so their analysis is linear in the
declarations. The effective list is found before the client describes anything, and the
client describes each distinct list once per prepared source, on the first operation
that inherits it. Each list is analyzed once and shared by every operation whose
effective list it is; what it retains is charged to `result_bytes` once,
as it is built, and cancellation is checked between declarations. A template is never
expanded past the client's `Limits::target_bytes`, the most a request target may hold:
expanded with its defaults beyond it, the source's analysis stops as an exhausted budget
(`target-limit`). Supplied values past the limit refuse before sending.

### Security selection

An alternative that needs a bearer token is usable over HTTPS. Over HTTP, it is usable
only at a loopback origin covered by the host's direct-route guarantee in
`Options.direct_loopback` (OA31-102). For direct connections, the reqwest client used to
qualify this adapter resolves `localhost` only to loopback addresses, which is one
condition a host relies on when choosing `DirectLoopback::Every`.

In OpenAPI 3.2, security keys first name entry-document components. Other
keys are URI references resolved against the applicable description base.

When the document of a security scheme is not supplied, the login that is meant may be the
one it describes. So under every 3.x kind nothing but context `security` then chooses, and
without it the call asks, offering each alternative that can be used (OA31-100). For
instance, `{"security":["companyKey"]}` chooses the alternative requiring exactly that
scheme, and `[]` a declared anonymous one. Credentials are supplied separately for the
destination origin. The operation and its input carry no scheme names. An alternative that
could not be used with its document either asks nothing, and a call left with no usable
alternative is refused. Under 3.2 the adapter then offers no other alternative after a 401
(OA32-033). A
pull cannot assume a host's election and reports the missing declaration.

Otherwise the adapter selects an alternative in this order.

1. the usable alternative whose exact scheme set context `security` names, `[]` naming
   the anonymous one. A set naming no usable alternative is asked for again, offering
   each usable alternative; it is checked before an anonymous alternative is used, so an
   explicit choice of authentication never becomes an anonymous request;
2. otherwise, an alternative whose every credential is also a declared parameter to which the
   request gives a value;
3. otherwise, the only usable alternative that needs credentials, deprecated ones not
   counted, when every scheme it names has one for the destination origin. Holding the credentials of one of several
   does not choose it, since different logins can act as different identities;
4. otherwise, the anonymous alternative when one is declared and nothing is configured for
   any other. A credential for the destination, or a parameter that supplies one, counts
   as configured, also when it completes no login or when its login cannot be used;
5. otherwise the caller chooses: the challenge offers each usable alternative, the
   anonymous one included.

A caller answers in advance by giving `security` with the credentials, and the adapter
keeps no choice between calls.

A required parameter that shares a login's field, such as an `api_key` query parameter, says
only that the field needs a value. It chooses no login, in any kind. Without a value of its own it
takes a credential of the chosen alternative and never one held for another. So steps 2 to 4
pass over an alternative that would leave it without a value, which elects no other, not even the
only one left. A challenge does not offer one either, and says that the input can give the value. Where context names such an alternative, or no other is left, the call is refused as
`parameter-required-absent`, naming the parameter. A preflight does not know the input, so it
does not predict that refusal.

All schemes of the chosen alternative apply together.
Alternatives with the same schemes count once, whatever scope
or role names they list, which never change the request. A defect disables only the
alternative that has it: an API key whose name is not a token, a header API key that
cannot be sent or that names a field the kinds own
([fields the kinds set](#fields-the-kinds-set)), a malformed scheme, such as one without a valid
`type` or an API key without a valid `name` or `in` (OA31-023), a name no
security scheme of the entry document answers to in 3.0 or 3.1 (OA31-022), or a `mutualTLS` scheme, for
which this implementation holds no client certificate. An alternative naming an undefined
scheme is never the anonymous one, even when it names nothing else. When no
alternative is usable at the destination, the
call cannot be sent and refuses; a target whose every alternative has a defect a kind
rule names is not offered by a pull, which reports it `excluded` under `OA31-098`
(`security-alternative-unusable`). Schemes that use the same credential field form one group. A credential under any
name in the group supplies it. Conflicting values refuse. A parameter of the API
key's own name can supply it as ordinary input. Pull makes that member optional
and explains that a credential of the chosen login supplies it when absent. Where the
description requires it and another alternative does not need the key, pull also says that a call
under that alternative needs it in the input. An exploded object
that emits the same query name keeps its pair alongside the key. When the Paths
key places the parameter under a different name, the request uses that place once.
A first-response 401 can ask again while a credential can still change.
[Authenticated calls](#authenticated-calls) describes the credentials themselves.

### Request media

Pull reports each malformed request or response content key. Well-formed siblings
remain usable. A sole malformed request key needs an explicit concrete `media`. An
optional PATCH body under it can still be left out without one, as below.
For a form field whose `contentType` needs a choice, pull selects the first
listed concrete type that can write it. A range-only declaration needs a
matching choice in `partMedia`. Encoded multipart text carries the declared
`Content-Transfer-Encoding`. Pull names that header and the field, except for a list with
`prefixItems` and for `items` without a `type` beside them.

When a body is supplied without `media`, its media is the operation's one declared key:
a concrete key is sent as written, and a single `*/*` or `application/*` normally resolves to
`application/json` subject to the POST, PUT and PATCH rules below. With several keys, it is the one concrete JSON type when there is
exactly one. A concrete key contains no `*`. The JSON types are
`application/json`, `text/json`, or a `+json` subtype, whatever its
top-level type, so `model/gltf+json` counts. A `text/json` key does not count beside an
`application/json` key, parameters aside, since ASP.NET Core declares the two for one
representation (OA31-033). Otherwise no body is sent without `media`: the call refuses
before any request. So `[application/vnd.acme+json, */*]` sends
`application/vnd.acme+json`, `[*/*]` with an object body sends `application/json`, `[application/json,
text/json]` sends `application/json`, `[text/json, text/plain]` sends `text/json`, and
`[text/plain, */*]` and `[application/json, model/gltf+json]` need `media`.

For POST and PUT, the adapter inspects the body schema under the sole eligible
wildcard, including static references and `allOf` at the root. It does not inspect
properties, choose a branch of `oneOf` or `anyOf`, or infer a format from an input
value. An absent schema still allows JSON. An unresolved root reference needs a
choice. A type constraint excluding strings keeps the JSON convention. Otherwise,
supply a concrete `media` when any of these conditions apply.

- Under `*/*`, the body declares `type: string` or a 3.1 or 3.2 type list including
  `string`. The text `hello` and the JSON string `"hello"` have different wire bytes.
- The body declares `format: binary` without an applicable `contentEncoding`.
- A 3.1 or 3.2 body with neither type nor content encoding names a concrete
  non-JSON `contentMediaType` within the range.

When the convention applies, pull leaves `media` absent and reports
`openbindings.openapi.wildcard-request-json` with the range and selected request
type. The choice of response media is separate. Where a choice is needed, pull
explains it and withholds the required body's binding or the optional body's
slot. An omitted optional body sends no content or `Content-Type`.

On refresh, for every method, a `media` that matches none of the request body's declared
keys, or ties between equally specific ones, is reported as `media-unmatched` without a
proposal. Pull neither removes it nor chooses another type, and the binding's other repairs
wait until the author settles it. When the target no longer takes a request body, a POST,
PUT or Swagger 2.0 binding is reported the same way. For any other method, pull can
propose removing `media` with the body slot.

A PATCH body follows a stricter rule in every kind, since its media type names the patch
format. Without `media` it is sent only under a sole concrete key, or, when every key is
`application/json` or `text/json` with the same schema and the same parameters,
`charset=utf-8` aside, under one of them, `application/json` before `text/json`, then
the key with fewer parameters, in any declaration order. Any other declaration needs `media`, whether or not this implementation can send each key.
So `[*/*]`, `[application/*]`, a sole malformed key such as `[json]`,
`[application/json-patch+json, text/plain]`,
`[application/json-patch+json, application/merge-patch+json]` and
`[application/json-patch+json, */*]` need `media`, and so do `application/json` and
`text/json` keys with different schemas. A binding's `media` applies the most specific
matching key as usual, a range included. Without that `media`, a call with a required
body refuses before input (`request-media-unchosen`). A call with an optional body left
out goes without content or `Content-Type`, and one that supplies the body is refused.
A pull writes no `media` for a PATCH body. It omits a required body's target as
`request-media-unchosen` and offers an optional body's target without the body, saying
why. On refresh it keeps an election that still matches and reports one the target no
longer matches, or matches twice alike, as `media-unmatched` with no proposal. It never
writes its own choice in place of either. An author who adds the body slot and `media` to
an offered optional body realizes a body the operation's input lacks. With the description
otherwise unchanged, refresh reports the binding `stale` and proposes only the input with
that body member, leaving the binding data as written.

The same rule holds for a body under any other method when one of its several keys is a patch
document type (`application/json-patch+json`, `application/json-patch-query+json`,
`application/merge-patch+json`, `application/senml-etch+json`, `application/xml-patch+xml`,
`application/yang-patch+json` or `application/yang-patch+xml`): `application/json` beside
JSON Patch can mean a new resource or a list of changes. A POST declaring JSON Patch alone
still sends it. In 3.2 the rule also holds for every QUERY body and for a body of a method
under `additionalOperations`, whose type decides what the request asks, so a sole `*/*`
there needs `media` too. A 3.2 key under which nothing can be sent, such as
`multipart/mixed`, counts among the declared keys. It is never passed over to send
another type.

With `media`, a concrete media type, the applicable declared key is the most specific one
matching it (RFC 9110 section 12.5.1), and `Content-Type` is `media` as written, but for
the UTF-8 label some text types take (below). A key
matches when its type and subtype equal `media`'s or are wildcards, and `media` carries
each of the key's parameters with an equal value. In both kinds, `type/*+suffix` also
matches a subtype ending in `+suffix` within the same top-level type.
The client uses the same ranking during request preparation (Q30-056, Q340 and Q341).
An exact subtype ranks before a suffix match, then `type/*`, then `*/*`.
Within a rank, a key with more parameters is more specific, and
two equally specific keys tie, so no body is sent. Types, subtypes, parameter names and a
`charset` value compare ignoring ASCII case, other values exactly, and a quoted value
equals the same unquoted one. So `"media": "application/ld+json; profile=\"p\""` applies
the key with that profile, and a `media` carrying no profile matches neither of two keys
that each carry one. An optional request body can be omitted even if its content map is
empty or no key matches the binding’s `media`. A pull offers the empty-map operation
without a body slot. Sending content requires a matching key (OA31-033). Two declared keys equal under these comparisons, such as
`application/json` and `Application/JSON`, and a key that does not parse, carries
`boundary` or holds CR or LF, make the request body unusable: no body is sent, with or
without `media`. The client describes only the keys its parser reads, so the adapter
matches the declared keys with the ones described, in order. A media type with a `*`
elsewhere inside its type or subtype, such as `application/x*y`, is one RFC 9110 admits and the
client's parser refuses: it is this implementation's limit, not a key that makes the body
unusable, so a call that would send it, under a binding's `media` or as the declarations'
own choice, refuses before any challenge (`request-media-unimplemented`), another key is
sent as usual, and a pull never writes one: a required body that only such a key could
carry omits its target as `request-media-unimplemented`, and an optional one is offered
without its body. A required body with an empty content map is unusable
(`request-media-empty`). The remedy points to the content map.

The body becomes content by the first row of the kinds' content table that matches the
media type chosen:

| Media type | Body value | Content |
| --- | --- | --- |
| JSON: `application/json`, `text/json`, or a `+json` subtype under any type | Any JSON value | Its JSON text, numbers exact |
| `application/x-www-form-urlencoded` | An object | Form fields, below |
| `multipart/form-data` | An object, or in 3.2 an array | Form parts, below |
| Any other `multipart/*` in 3.2 | An array | [Parts without names](#lists-of-parts) |
| In 3.2, `application/jsonl`, `application/x-ndjson`, `application/json-seq` or a `+json-seq` subtype, and `text/event-stream` | An array of the items | Each item as its format frames it, below (OA32-041) |
| Text: `text/*`, or any type with a `charset` | A string | Its UTF-8 octets. The rules below determine the accepted charsets. |
| Any other but `multipart/*` | A canonical Base64 string | The octets it encodes |

In 3.2 a sequence of items is one array. `[{"n":1},null]` under `application/jsonl` sends the
lines `{"n":1}` and `null`, and an empty array sends no octets. An item of an event stream is an
object with a string `data` and any `event`, `id` and `retry`. An event that a reader would not
give back as supplied is refused with class `cannotBeSent`: one without `data`, with another
member, a negative `retry`, a CR in a value, an LF in `event` or `id`, or U+0000 in `id`. All of
it is written before the request is sent. The operation takes one input value, so nothing is
uploaded as it arises (OA32-035). A pull offers an array under the declared `schema`, with
`itemSchema` for each item (OA32-036). A member of a form in one of these formats is not sent
yet. The other kinds take such content as text or Base64.

Under `text/plain` with no `charset`, text is sent as UTF-8, and a string holding a
non-ASCII character is labelled: `Content-Type` is the media type chosen followed by
`; charset=utf-8`, so `"media": "text/plain; format=flowed"` sends
`text/plain; format=flowed; charset=utf-8` (OA31-036, OA31-074). RFC 2046 makes US-ASCII
that type's default, and the label states what a reader honouring it would misread. An
all-ASCII string keeps the type as written. The same UTF-8 label applies to
`text/xml` and `text/xml-external-parsed-entity`. A non-ASCII body under either type
with no charset is refused if its XML declaration names an encoding other than UTF-8.

A body of another JSON type refuses before any request. JSON Patch and Merge Patch are
`+json` media types, so a PATCH body in either is sent as its JSON text. The client sends
JSON content only under `application/json` and `+json` types, so a `text/json` body
reaches it as the octets of the same JSON text. Without a body no media is chosen. In 2.0, 3.0 and 3.1 a request body whose only keys are `multipart/*` types other than
`multipart/form-data`, which the kinds exclude, cannot be sent. When it is required, its
target is not offered: a pull reports it `excluded` under rule `OA31-073`, which applies
that exclusion of OA31-132 (`openbindings.openapi.request-media-excluded`). When it is
optional, a call without a body is sent (OA31-055) and a pull offers the target without
its body; a body with a key that does not parse is unusable (OA31-035), which is no
exclusion, and so is one none of whose keys parses: when required its target is not
offered (`request-media-unusable`), and when optional it is offered without its body.

A form body is fields in ascending order of the member names' UTF-16 code units, a
member's own fields in order. A member whose Encoding Object sets `style`, `explode` or
`allowReserved` is serialized as a `query` parameter with those fields would be, its names
and values percent-encoded as in a query (a space `%20`, `*` `%2A`, `~` as written), and
under `allowReserved` its values as a query parameter's are. Any
other member is its value under its Encoding Object's `contentType`, or OAS's default for
its property schema (`object` JSON, `string`, `number`, `integer` or `boolean` text, any
schema admitting every type Base64, several types or no schema by the value's JSON type), with JSON
compact and its members sorted. In a 3.1.0 or 3.1.1 entry document, a string with
`format: binary` and no `contentEncoding` defaults to `application/octet-stream` (OA31-078, OA31-079).
Its URL-encoded field carries the canonical Base64 text. In 3.1.2 the same
string defaults to `text/plain`. A member whose schema declares `contentEncoding`, whatever
its `type`, is its own text and is never decoded, even beside a `contentType`, so a list or
range there changes nothing (OA31-085, rulings R3-10 and R3-13), and so is each item of an
array value whose `items` declares `contentEncoding`, whatever the property's `type`
(ruling R3-12). An array value takes its coding from `items` alone: under a property schema
that declares `contentEncoding` and `items` that do not, or no `items`, its items take the
member's media type, so beside an octet `contentType`, or under the default for a `string`
with `contentEncoding` or a schema admitting every type, each URL-encoded field carries its canonical Base64 text (Q299). A member's name and value
take the URL Standard's `application/x-www-form-urlencoded` serializer: a space `+`, ASCII
alphanumerics and `*-._` as themselves, every other octet `%HH`, and a line break in text
`%0D%0A` (ruling R3-5). An array member is one field per item under its media type,
whatever that is, and null contributes nothing. A member that sends nothing (null, `[]`,
in the media branch an array of nulls, and in the style branch `{}`) is not planned, in
either form, so nothing about its own schema or `contentType` refuses the body, which an
Encoding Object or a Media Type schema that makes the body unusable still does. Unlabelled
form text uses UTF-8 by default. Multipart `_charset_` accepts UTF-8 or US-ASCII, compared
ignoring ASCII case. Any other name refuses the form. US-ASCII also refuses non-ASCII text
in a part without a `charset`, including style-branch parts. Both conflicts are `cannotBeSent`
(OA31-074). Parts retain their existing labels. Text under an explicit `charset` holds only
what that charset can. The client's own form writer spells these the same way, but it refuses a
`contentEncoding` member and a Base64 octet member, which the kinds send, and leaves a
line break as written, so the adapter writes these octets itself, within the client's
limits as it goes ([limits](#embedding)). A 3.0 or 3.1 form that the client writes, such as one
under `arrayFormat`, is given to it with each line break in text as CR LF. For 3.1 and 3.2, read the dialect of each resource used for a form
(OA31-079 and OA32-020). A resource root's `$schema` overrides the document default.
This adapter inspects Draft 2020-12, OAS 3.1 base and 2024-11-10, and OAS 3.2
2025-09-17 and 2026-02-26 in both kinds. The OAS 3.2 default is 2026-02-26.
The entry document still determines the HTTP serialization rules. For example,
an explicit 3.2 schema dialect does not turn a 3.1 request into a 3.2 request.

A required form that needs an unsupported dialect is omitted as
`request-body-dialect-unsupported`. The same request through a manual binding
stops before dispatch with `notSupported`. For example, `/oas/3.2/dialect/base`
is not a recognized identifier. Check the effective declaration with the API
author before changing it. A misplaced declaration is a separate document defect
(`request-body-dialect-unusable`). The adapter follows static schema references in the Media Type schema,
its named properties and their items through the supplied resource graph. In 3.1 the
property's dialect and the keywords beside its reference apply together (OA31-019,
OA31-079). An unresolved reference, a dynamic reference, or conflicting wire facts can
prevent the adapter from preparing the form. Pull omits an unsendable required body
and still offers an operation with an optional body for calls without content
(OA31-023). A Media Type schema of an unsupported dialect that declares no property is also refused.
A media-branch URL-encoded member with different representations in a `contentType` list uses the concrete type selected in `partMedia` (OA31-085, OA30-020). A comma inside a
quoted parameter value is data, not a list's separator, so `text/plain; note="a,b"` is one
media type, sent in either form.

A multipart body has the same members, each a part in the same order: a media-branch
member's part carries `Content-Disposition: form-data; name="<name>"`, with
its [file name](#file-names) if one is given, or
`filename="blob"` when its media type falls in the content table's last row, and
`Content-Type` with that media type; its content is the value's octets under it, text as
written. The adapter gives the client each part's name, media type and octets, or under
OAS's default its value, and the client frames them. The adapter frames composed members
and bodies with `partMedia` choices directly. It also frames a 3.1.0 or 3.1.1
form using the binary string default, with decoded octets and `blob` as the default filename.
Both choose a boundary that occurs in
none of them, trying `openapi-boundary-` and 16 hexadecimal digits counting up. The adapter
charges the body as the client does before any challenge: its framing against
`limits.body_bytes`, its copied names against `limits.form_metadata_bytes`, the client's
work against `limits.form_work`, and the boundaries the parts hold against
`limits.boundary_attempts` ([limits](#embedding)). A style-branch
member is serialized as in a form-urlencoded body, and each pair is a part carrying
`Content-Disposition` with the pair's name (`tags`, a member name of an exploded object,
or `filter[a]` under `deepObject`) and the value's octets, with no `Content-Type` and no
percent-encoding: an exploded `["1","2"]` is two parts `1` and `2`, and a non-exploded
one part `1,2`. Since nothing in a part is percent-encoded, `allowReserved` changes
nothing there, and an item or object member name holding the delimiter that joins it as
written (`,`, a space under `spaceDelimited`, `|` under `pipeDelimited`), or a `deepObject`
member or its member name holding `[` or `]`, cannot be sent, with or without
`allowReserved`; a percent-encoded triple is data. The adapter checks and charges the
pairs, and gives the client the member's value to serialize. A part name that is not
ASCII or holds `"`, `\` or a control
character, text in a
charset other than UTF-8 or US-ASCII, and non-ASCII text under `charset=us-ascii` cannot be sent; text with no
`charset`, a style-branch part's included, is sent as its UTF-8 octets, which RFC 7578
reads in the form's charset. A non-identity coding sends the supplied encoded string as text with one `Content-Transfer-Encoding` header. Under OA31-084 either branch reads an identity coding on the member or, for an array value, its item schema. The three coding names compare ignoring ASCII case. Pull projects canonical Base64 text. Each non-null value sends its decoded octets in one part under the member name, with the usual branch headers and no `Content-Transfer-Encoding`. A property `type` that includes
`"null"` chooses by its other type. A part goes without any other header its
Encoding Object declares, also a required one, since RFC 7578 allows a form part none
(OA31-083), and pull says so for a required one of a member the schema declares
(`part-header-left-out`), a transfer header that names no coding included. In either form a
`contentType` that is not a media type makes the request body unusable, even for a member not sent. A member whose media type OAS's defaults take
from its value, with no property schema or a `type` naming no row of the default table,
is a part under that value's media type: an object or array `application/json`, any other
value `text/plain`, an array member one part per item by each item's value. Under OAS's
default the client chooses each part's media type itself, and the adapter gives it the
part's value, its text as a JSON string or its compact JSON, so that it chooses the
adapter's; where it would choose another, the part is refused before any challenge (see
[what waits on the client](#what-waits-on-the-client)). Refused for now: an Encoding
header reached through `$ref`, which may be required, and the same schema forms as
form-urlencoded, in either branch. For a 3.1 property or item, the adapter reads type constraints through
`$ref`, `allOf`, `oneOf` and `anyOf` (OA31-079). A single non-null type chooses
the same row as its inline declaration. The adapter frames composed parts directly.

For a media-branch multipart member whose `contentType` is a list or range, the binding's
`partMedia` selects one concrete type. The adapter sends that type as written. A concrete
alternative must match including its parameters. A range can match a choice with additional
parameters, using OA31-033 to OA31-035 for comparisons. When a request carries content, all
entries must match the selected Media Type Object, including entries for omitted members.
An unmatched entry makes the binding `unusable`. When a supplied member needs a choice,
omitting that choice is `cannotBeSent`. A bodyless request skips the declaration check. Malformed `partMedia` is
`notValid` regardless of whether the request has content (OA31-024, OA31-078).

For 3.0, OA30-017 reads a form property or item’s type and format through `allOf` and
Reference Objects. Conflicts that give no default refuse a supplied member without an
explicit `contentType`. The adapter frames composed 3.0 multipart bodies from the checked parts.

In the 3.0 kind a request body on GET, HEAD, DELETE, OPTIONS or TRACE has no meaning
(OA30-013). The kind refuses supplied request content, and pull omits the payload member.
In the 3.1 kind these methods can send a declared body except on TRACE (OA31-109).
A 3.0 operation without `responses` lacks a required field, but the field says nothing about the
request, so the call is sent, with no `Accept` (OA30-009). No edition defines a `$ref` in an
operation, so a call ignores one and a pull says what it points to (OA31-023). An operation
that declares no parameters, request body or responses beside its `$ref` is refused, since a
call would leave out what its author keeps elsewhere (OA31-006).

A 3.0 form body follows OAS 3.0.4's form rules (OA30-014 to OA30-020), which differ from
the above in four places. In `multipart/form-data` an Encoding Object's `style`, `explode`
and `allowReserved` are ignored, so every member takes the media branch and no part is a
style-branch part; form-urlencoded keeps the style branch. A member's default media type
is keyed on its Schema Object's `type`, a string naming one of OAS 3.0's six types with
`nullable` changing nothing, and on `format`: `object` JSON, `string` with `format: binary`
Base64 octets, `string`, `number`, `integer` or `boolean` text, an array's items by
`items`, and no schema, no `type` or another type name following the value, where 3.1 sends a
schema without `type` as octets. A member whose schema declares `format: byte`, whatever
its `type`, is sent as its own text in form-urlencoded content, whatever its `contentType`
(OA30-020, ruling R3-13), and so is each item of an array value whose `items` declares it,
whatever the property's `type`; a multipart part whose schema,
the member's property schema or, for a member whose value is an array, its `items` alone,
declares `format: byte` carries its Base64 text and `Content-Transfer-Encoding: base64` (OA30-019).
So the items of an array value under a `string` with `format: byte` whose `items` declare
no coding are octets, as under `format: binary`. `jsonSchemaDialect` and `$schema` carry no
meaning either, and the members beside a Reference Object's `$ref` are ignored (OA30-017),
so a static reference supplies its target’s wire facts. If the reference cannot be resolved,
a member that needs those facts refuses when supplied. Other members can still be sent. A multipart member whose media type its value decides is a
part as in 3.1.

An absent 3.0 `type` keeps that fallback. OAS 3.0 has no list of types, so in
`multipart/form-data` a `type` holding a list gives its member, or that member's items, no
default media type, whether the list is in the member's own schema, behind a `$ref` or in
an `allOf` entry (OA30-017). The member's own `encoding.<member>.contentType` then types its
part. For example, with `"type": ["string", "null"]` and `contentType` `application/json`,
the value `{"n":1}` is sent as one `application/json` part. Without a `contentType` a
supplied value is refused (`body-unsendable`), and a body without the member is sent. Pull
then offers the form without that member, says so with `form-member-not-sendable`, and
offers no form that requires it. In form-urlencoded content the value decides, as it does
for any other `type` that names no 3.0 type.

### Fields the kinds set

- With the binding member `responseMedia`, **`Accept`** lists the selected type and
  media for statuses selected by an array `failure`. Exact status declarations take
  precedence over a range and then `default`. At least one effective 2xx content key
  must cover the selected type and subtype. Parameters named by both must agree. The binding
  may omit a declared parameter or supply an additional one. A final 2xx with content must match its type, subtype and
  selected parameters or the call ends with `openbindings.openapi.response`. A `charset` on a
  JSON type is not compared, since JSON is UTF-8 whatever the label says (OA31-117). A missing
  Content-Type means `application/octet-stream`. A mismatch confined to parameters names the
  shorter `responseMedia` that accepts the received type.
- Without a selection, **`Accept`** lists the distinct media ranges of the target's Response Objects, every
  status and `default`, references resolved, each in one spelling: lowercase type,
  subtype and parameter names, a lowercase `charset` value, parameters in ascending order
  of name, `; ` between, and a value quoted only when a token cannot hold it. Equal
  spellings count once, and they go in ascending order of that spelling, joined by `, `
  without weights, so declaration order never changes the field. It is omitted when none
  is declared. A malformed response media key is ignored. A key carrying `q` makes
  the target unusable (`openbindings.openapi.response-media-key-unusable`). In 3.2,
  `multipart/mixed` is left out, since the kind cannot read it (OA32-021).
  `text/event-stream` is named under any status, an error's included.
- **Header names an API key cannot use:** connection-specific fields (`Connection`,
  `Keep-Alive`, `Proxy-Connection`), `Host`, `Transfer-Encoding`, `TE`, `Trailer`,
  `Upgrade`, `Expect` and every name beginning `Proxy-`; the fields the kinds
  own, `Accept`, `Accept-Encoding`, `Content-Type`, `Content-Encoding` and
  `Content-Length`; and `Content-Language` and `Content-Location`, which a redirect that
  changes the method removes with the content. An alternative using one is unusable, and
  other alternatives stay usable.
- **Cookies:** the only cookies are cookie parameters, cookie API keys, and the value of a
  header parameter or header API key named `Cookie`, in one `Cookie` field; a `Set-Cookie` never affects a later request. A host keeps no cookie jar.
- **`Accept-Encoding`** names only the codings removed; it is a host duty, described under
  [content codings on the native host](#content-codings-on-the-native-host).

### Outcomes

The received response decides: the description's response declarations never change how
a response is read. A final response counts only with complete evidence: the request was
dispatched with no execution error, the body is complete, and header delivery is
`HeaderDelivery::Complete` with no header omitted. Without it, truncation, a
transport failure or abandonment is an exchange failure: `ERR_EXECUTION_FAILED` with no
value. A request the host reports it never dispatched, through `Outcome::not_dispatched`
or the client's admission, was not sent: on the first request the call refuses with
`ERR_REFUSED`, and after a redirect the exchange fails. A successful response emits at
most one value.

| Final response | Outcome |
| --- | --- |
| An unsolicited 101 (OA31-117), or any status below 200 delivered as final | `ERR_EXECUTION_FAILED` |
| Any 2xx | Success with the value its content becomes, none without content, or the object an `output` member map makes of it |
| A 401 answering the invocation's only transmission, with no redirect followed and either a safe method or a host that resends nothing, on a target with a usable alternative that needs credentials at the destination (only the elected alternative for incomplete 3.2 declarations) | `CONTEXT_REQUIRED`, asking for that origin's credentials |
| A 407 | `openbindings.openapi.status` |
| Any other non-2xx that a `failure` key matches | Success with the value its content becomes, none without content |
| Any other non-2xx, when a string `failure` expression gives a result | Success with that result, `null` and `false` included |
| Any other non-2xx, with no result from `failure` | `openbindings.openapi.status` |

- **An `output` member map** has the response view's shape, each value naming the output
  member that holds it: `{"body": "parcel", "header": {"ETag": "etag"}}` turns a 200 into
  `{"etag": "\"v3\"", "parcel": {...}}`. The output value is an object. The `body` member
  holds the value the content becomes, and is omitted without content; `"*"` places the
  members of an object value instead. Each `header` member holds that field's value in
  the response view, and is omitted when the field is absent. The view keys fields by
  lowercase name, joins repeated field lines with `, ` in the order received, and leaves
  out `set-cookie`, `connection`, `keep-alive`, `transfer-encoding`, `te`, `trailer`,
  `upgrade`, `content-length`, `content-encoding` and every field `Connection` nominates.
  Pull reports `output-header-unexposed` for each mapped field the view always omits.
  Validation hosts can read these warnings with `unexposed_output_headers`.
  A value that is not an object under `"*"`, or a spread member sharing a header member's
  name, completes with `openbindings.openapi.response`. The status is never available,
  and nothing is evaluated. The map shapes only a 2xx.
- **`failure` keys** are response keys in OpenAPI Responses syntax for a 3xx, 4xx or 5xx
  status, other than `default`: a status code such as `"404"` or a class such as
  `"4XX"`. A final non-2xx that matches one is an answer the binding accepts, and its
  content becomes the output value as a 2xx's would, unshaped by an `output` map. Only
  the content crosses: the status never reaches the caller. Every other 401, and every
  403, is an ordinary non-2xx that `failure` may map. A 407 comes from a proxy and is
  never mapped. A first-request 401 never reaches `failure`.
- **The first-request 401** completes with a challenge for the destination's credentials,
  offering each usable alternative that needs them. Under 3.2, while the
  document of a scheme is not supplied, only the explicitly selected alternative is eligible. An anonymous
  election leaves the 401 as an ordinary response. A challenge omits response details,
  including content, `WWW-Authenticate` parameters and realm. It also omits any
  credential the request carried. A challenge after credentials were supplied means they were rejected, so an
  application acquires new ones rather than sending the same again. With one
  transmission and no redirect, that request is the whole operation, which RFC 9110
  section 15.5.2 says has not been applied. A safe method (GET, HEAD, OPTIONS, TRACE)
  requested no effect, so whatever a host resent, its 401 asks for credentials. For any
  other method the rule needs the host's `no_retries` declaration, which the outcome
  records: after a host that manages its own resending, which may have sent the request
  twice, a 401 to such a method is an ordinary non-2xx.
- **The kind's codes.** `openbindings.openapi.status` is a final non-2xx that nothing
  maps, including a 3xx that is not followed, which [redirects](#redirects) describe.
  `openbindings.openapi.response` is a complete final response that cannot become a
  value: content in a media or charset the kinds cannot read, malformed JSON, a coding
  still on the body, content on a 205, or content that nests deeper than `limits.depth` or
  holds more values than `limits.nodes`. Neither carries data, so no status, header or
  body reaches the caller; the host may have that response's status, `Retry-After` and
  content as [diagnostics](#embedding) of its own. Content beyond a size this
  implementation bounds, such as `body_bytes`, was not taken in whole, so it is an exchange
  failure where the call reads it. An unmapped status, a first 401 and a redirect that is
  followed read no content, and end or go on as usual (OA31-117). They are exported as `CODE_STATUS` and `CODE_RESPONSE`.

How content becomes a value:

- **No body value** for a 204, a 304, a response to HEAD, or zero decoded octets
  without a `Content-Type`. HTTP framing gives a 204, a 304 and a response to
  HEAD no content, so bytes a host delivers with one are an exchange failure, and a 304 is
  read before its codings, whatever its `Content-Encoding` or `Content-Type` says. A 205 must have no content: an
  empty 205 emits no value, and a 205 with content completes with
  `openbindings.openapi.response`.
- **Typed zero-length representations** follow the same decoding rules as other
  representations. Empty text and empty binary data both yield `""`. Empty JSON
  fails decoding. In 3.2, or with `responseRecords`, a final 2xx JSON Lines, NDJSON or JSON text sequence the
  binding accepts gives one value per record, and an event stream one per dispatched
  event ([records and events](#records-and-events)).
  In 3.2 any other complete JSON sequence, such as a non-2xx one, becomes one ordered array, and an
  empty one yields `[]`. There an incomplete item fails the whole representation, and the
  decoder never emits a partial array. In 3.2 any other event stream, such as a non-2xx
  one, and mixed multipart remain unreadable.
- **Discarding a successful response.** Set `"output": false` on an operation
  whose contract admits no values. To discard a readable response, use
  `"output": "()"` in the binding data. The JSONata expression yields undefined.
  The response still has to pass decoding and media checks.
- **Otherwise the one `Content-Type` decides the value:**
  - JSON media, `application/json`, `text/json` or any `+json` type with any
    parameters, become the JSON value;
  - text media, `text/*` or any other type with a `charset` parameter, become a JSON
    string;
  - anything else becomes a Base64 string (RFC 4648 section 4, padded) of the octets;
  - no `Content-Type` is read as `application/octet-stream`: Base64, with no sniffing;
  - more than one `Content-Type` field, or one that does not parse as a single media type
    under RFC 9110 section 8.3.1 (a list does not parse), cannot become a value.
- **Text** with no `charset`, or with `charset=utf-8` in any case, is read as UTF-8.
  `charset=us-ascii` is read as US-ASCII, so every octet must be below 0x80. A leading
  UTF-8 byte order mark is not part of the string. Text that is not valid in its charset,
  any other charset (aliases such as `utf8` included) and a repeated `charset` parameter
  cannot become a value: the kinds read text in UTF-8 and US-ASCII only.
- **JSON** is parsed once, from the delivered bytes, and every number keeps its exact
  token text. A leading UTF-8 byte order mark is ignored. Duplicate member names take the
  last occurrence, at every depth: the value holds each name once, where its last
  occurrence stood, and only a value that has duplicates is rebuilt. Invalid JSON,
  including an escape denoting an unpaired surrogate, cannot become a value.
- **Content codings.** `Content-Encoding` lists codings in the order applied, and
  `identity` is no coding. This implementation removes no coding itself. A body still
  carrying a coding, which the host reports as `Provenance::Wire` or `Provenance::Unknown`,
  cannot become a value, even when it is zero octets. Bytes the host reports as
  `Provenance::Decoded`, or `Provenance::HostDelivered` from a Fetch host whose platform
  removes codings, are read as delivered. The adapter adds no `Accept-Encoding` header;
  [invocation details](#invocation-details) state the host's duty.
- **Headers become values only through `output` or `failure`.** An `output` member map names
  the headers it takes, and a [JSONata expression](#jsonata-expressions) reads `$headers`.
  Nothing else from a response header reaches the emitted value.

A text or Base64 value, and JSON parsing, stay within the SDK's default JSON limits
(32 MiB); JSON is also bounded by the client's `body_bytes`, `depth` and `nodes` limits,
where `nodes` counts JSON values at every depth and a member name is not a value.

Always drain and check the terminal outcome; receiving an output alone does not establish
success. Cancellation and other post-dispatch failures do not promise rollback or
authorize retry.

### Redirects

A 301, 302, 303, 307 or 308 with a `Location` is followed, up to 20 times. The client
derives each next request with `PreparedRequest::follow_redirect`, and the adapter sends it
through the same `Transport::execute` as a separate call, so every hop passes the host's
admission and destination policy. The adapter applies the kinds' URL checks before the
client derives the next request. It also applies the invocation's credential history.

- **Methods and content.** A 303 changes every method but GET and HEAD to GET without
  content; 301 and 302 turn POST into GET without content; otherwise the method and
  content are repeated. Dropping the content also drops `Content-Type`,
  `Content-Encoding`, `Content-Language` and `Content-Location`, so a 3.1 GET that
  carries content keeps it, and its content fields, on a 303. Repeated content keeps its
  `Content-Encoding` on another origin too.
- **Target.** `Location` resolves against the request's target as a URI reference, and
  its fragment is dropped. A followed hop uses that target as given. The client refuses
  to follow a `Location` that repeats an applied query API key at an origin other than the
  destination origin, and the 3xx is the final response (OA31-113). One back at the
  destination origin that repeats the key is followed as written. A key that the Paths key writes is
  published in the description, so a `Location` that repeats it is followed to any origin.
- **Credentials.** A credential goes only on requests to the destination origin. On the
  same origin (scheme, host and effective port, compared lowercase) the request keeps its
  header and cookie credentials. The client drops them on the first hop to another
  origin, along with sensitive fields, including every header parameter the adapter marks
  under OA31-115. These fields stay absent on later hops. `Accept` and the content of a
  followed 307 or 308 are repeated.
- **Limit.** At most `Limits::redirects` redirects are followed, taken from
  `Options.limits`: 20 by default, the Fetch standard's limit. A lower setting applies; a
  higher one is held at 20.

Cancellation is checked between hops, the invocation's and the host's own, and dropping the
invocation still cancels the hop in progress. Each hop is a new request the server asked for, not a replay.

The adapter checks URL validity and scheme downgrades before the redirect limit.

- **An https to http redirect** is not followed. That 3xx is the final response and is
  read under the outcome rules: a non-2xx that completes with
  `openbindings.openapi.status` unless `failure` maps it.
- **A 300, 304 or 305, or a redirect with no `Location`,** is the final response, read
  the same way.
- **An unusable `Location`** is not followed, and the 3xx is the final response, read the
  same way: one sent in several field lines, one that is not UTF-8 or not a URI reference,
  or one that resolves to a URL that cannot be sent: one the URL Standard's parser rejects,
  that is not `http` or `https`, that holds userinfo, or whose serialization is not an
  RFC 3986 URI.
- **A redirect beyond the limit** is an exchange failure, as the Fetch standard's
  network error is.
- **A redirect received with a transport failure or a truncated body** is an exchange
  failure: the host did not receive that hop completely, so no next request is derived
  from its headers.
- **Incomplete header evidence** is an exchange failure: following needs
  `HeaderDelivery::Complete` with no header omitted, so a truncated header list cannot
  hide or forge a `Location`.
- **A browser's opaque redirect** is an exchange failure. A browser Fetch host hides
  the redirect, exposing neither its status nor its `Location`, so the adapter can neither
  follow it nor read it as the final response. Letting the platform follow it instead
  would skip the credential and downgrade rules above, so a host that cannot observe a
  redirect makes the call unsuccessful: a limitation of browser hosts, not a setting.
  Native and custom hosts deliver the real 3xx, and so does the client's Fetch companion
  on the Worker profile: the [workerd harness](https://github.com/openbindings/openapi/tree/main/examples/openapi-workerd-harness)
  shows this adapter receiving a 307 there and sending the next hop itself.

### Context

In this adapter, binding context is an object an attempt can supply with information for
the selected binding beyond the document's declarations and the operation's input and
output values. Some requests require binding context to proceed and others need none. A
request can require a server choice, a security choice or credentials, and a security
choice can be required when no credential is. An attempt whose context leaves out what its
request requires ends with a challenge unless the request is refused first. The kinds read
three members of the object, with no kind prefix, and give no meaning to any other member,
the earlier `configuration` included:

```json
{
  "server": {"url": "https://{region}.api.example/v1", "variables": {"region": "eu"}},
  "security": ["ServiceToken"],
  "credentials": {"https://eu.api.example": {"ServiceToken": "application-supplied-token"}}
}
```

| Member | Holds |
| --- | --- |
| `server` | `{url?, variables?}` naming a declared server and its variable values, or `{baseUrl}` replacing the effective servers ([servers](#servers)) |
| `security` | An array of distinct scheme names, the exact set of one alternative; `[]` is the anonymous one ([security selection](#security-selection)) |
| `credentials` | An object keyed by canonical origin, each value an object of credentials keyed by scheme name ([authenticated calls](#authenticated-calls)) |

A context the kinds cannot read refuses before anything it supplies is used: a `server`
with another member or a non-string variable, a `security` that is not an array of
distinct strings, `credentials` whose keys are not canonical origins or whose values are
not objects, or a string anywhere among them that does not decode, such as one holding an
unpaired surrogate escape: a credential, a scheme name or any member name or string under
any origin, not only the destination's or a scheme the target names (OA31-127). Such a
string never counts as absent. A missing destination is challenged first, because the destination's origin
keys the credentials, then security selection and credentials. No host is entered before a
challenge or refusal, and a request that can be refused without context is refused
before any challenge. Context applies to the one attempt it is passed with: supply
corrected context in a deliberate new invocation. The adapter neither stores choices nor
retries.

A challenge is the context interface's `{message, schema}`. Its `schema` describes the
whole context object to supply on the next attempt, and nothing outside it should be
supplied. It requires the server fields this attempt applied, once, as a `const`: only
the recognized, non-secret fields that decided the destination, a `url` that named the
server and the variables its URL substitutes, so a supplied value for a variable the URL
does not use never reappears. Then it asks for what the step needs: a `server.url`, with
the variables it still needs where one URL is declared twice or names a live server, or
one security alternative. A server challenge requires every variable already chosen as a
`const` beside those it asks for, so an answer cannot move the destination the caller
chose. A security alternative requires its exact `security` set and every
credential it names under the destination's canonical origin, whether or not some were
supplied already; the anonymous alternative requires `security: []` alone. Alternatives
are titled `oneOf` branches, told apart by their sets, so an answer to one never satisfies
another; the server fields are required once, beside the `oneOf`, so a caller answers with
them and one branch. A single alternative is the schema itself. Bearer tokens and API
keys are `writeOnly` strings with a description of the credential. Basic asks for a
plain string user name and a `writeOnly` string password. A declared server's branch is titled by its URL and carries the document's own
`description` of it. Messages and other titles are fixed text whose only variable parts
are canonical origins and scheme names; no response text and no secret appears. A scheme's
name can be a URI in OpenAPI 3.2 (OA32-022). A title and a message then show it without its
userinfo and with the values of its query masked, while `security` and `credentials` in the
schema hold it exactly, since an answer has to repeat it. Every challenge is written
incrementally within `Options.result_bytes`; one that would not fit refuses with
`ERR_REFUSED` and is never offered truncated.

### Content codings on the native host

The kinds require a request to name only the content codings that can be removed:
`Accept-Encoding: identity` when none can. Fetch hosts' platforms own codings. The client's
reqwest companion at the pinned revision sends `Accept-Encoding: identity` when the
request carries none, removes no coding and reports `Provenance::Wire`, so a native host
using it needs to add nothing; a response that is coded anyway completes unsuccessfully.

## OpenAPI 3.2 request representations

A JSON `querystring` parameter occupies the whole query. For a parameter
named `filter`, the native input `{"querystring":{"filter":{"a":1}}}`
gives `?%7B%22a%22%3A1%7D`. A supplied null gives `?null`. A literal
query in the Paths key cannot share that query. Alternatives requiring
a query API key are unavailable for that invocation, including after a
401. An explicit election of such an alternative requires reselection
if another is usable. Otherwise the call is refused. Omitting an optional
parameter leaves a query API key available.

Text and `application/jsonpath` content goes the same way: the text `a[0]=b` gives
`?a%5B0%5D%3Db`, and an empty text `?` alone. Content of another type is a string in Base64
for its octets. Some formats do their own percent-encoding, and a description does not say
which. A binding with `"querystringEncoded": true` sends the content as it is, with an
apostrophe as `%27`: `a%5B0%5D=b&c=d` gives `?a%5B0%5D=b&c=d`. Content with a space, a `#` or
an incomplete percent escape is refused with class `cannotBeSent` (OA32-014).
The input pointer identifies the value the adapter could not send. If the operation
requires that exact text, ask the binding author to check whether the format already
encodes the query. Changing `a b` to `a%20b` in the input would violate a schema
that requires `a b`. With ordinary encoding the adapter sends that space as `%20` itself.

For a `querystring` form, `querystringPartMedia` selects a member's type. A range or
a list of types that write different representations requires a choice (OA32-014,
OA31-078). A concrete list whose types write admitted values identically does not.
For example, `application/json` and `text/json` both write JSON. This adapter can
still refuse before sending if its writer cannot handle the list. It can also
refuse when a query API key supplies a field whose media choice the writer cannot apply.
The entries are checked when a call supplies the form. Pull chooses the first concrete type of
a list. It withholds an operation that must send a member with only a range, and otherwise says
that the member needs a choice.

A member of a `querystring` form can itself hold a URL-encoded form (OA32-030). For
example, when `o` holds such a form, `{"o":{"a":"1","b":"2"}}` gives `?o=a%3D1%26b%3D2`.
This adapter cannot apply `partMedia` or `arrayFormat` choices inside that nested form.
For an otherwise valid request with either choice in `querystringPartMedia` for that
object, the adapter refuses before sending a request, with class `notSupported`.

For a Link header or body declared with `application/linkset`, supply
the modeled link set. For example,
`{"linkset":[{"next":[{"href":"/more"}]}]}` gives `</more>; rel="next"`.
Language tags in `hreflang` and extended titles must have RFC 5646 syntax.
The writer retains their spelling and performs no registry lookup.

### Lists of parts

A body under `multipart/mixed`, `multipart/related` or any other `multipart/*` type but
`multipart/form-data` is an array with one item for each part, in order (OA32-042). An object or
an empty array cannot be sent. The part at a position takes the `prefixEncoding` entry there, else
`itemEncoding`, and the schemas that `prefixItems`, `items` and `itemSchema` give it. An item that is
an array is one part. A `null` is sent as JSON, or the call is refused, since leaving it out would
move the later parts.

A part declared under a sequence format, such as JSON Lines, holds the items of an array, framed as
in a body of that type (OA32-041).

A string is no form, no list and no sequence. It is sent for such a part only where the part's
schema declares a `contentEncoding`, or its `Content-Transfer-Encoding` header has a schema that
requires one coding (OA31-084). It then goes out as its own text with that header. Under `7bit`,
`8bit` or `binary` it is Base64, and its octets go out without the header. A field of a URL-encoded
form has no such header: its schema alone declares the coding, and it goes out as its own text
whatever the coding (OA31-085). An `anyOf` or `oneOf` in which an entry states no type declares no
coding (OA32-020).

A named field declared under a sequence format is written from an array too (OA32-041), in a
multipart form, a URL-encoded one and a whole query. This implementation does not send such an array
yet, so the call is refused, and a pull leaves the field out and reports `form-member-not-sendable`, and a form that requires
the field is not offered. In a whole query, a pull still describes the field as declared.

A `multipart/form-data` body may be an array too, which keeps the order of its parts and lets a
name repeat. Each item is an object with one member, the part's name and value:
`[{"note": "a"}, {"note": "b"}]`.

`partMedia` chooses by position where the declaration has `prefixEncoding` or `itemEncoding`: `"1"`
is the second part, and `"*"` every part under `itemEncoding` that no key names.

`partHeaders` in the native request gives the headers of parts without names (OA32-043). A key is a
JSON Pointer into the body, and its value an object of the headers that the part's Encoding Object
declares. This binding data takes the first part's headers from the input member `links`:

```json
{"path": "/pages", "method": "post", "input": {"body": "parts", "partHeaders": {"/0": "links"}}}
```

A header is written like a header parameter. The call is refused when a required header has no
value, when a key names no such part, and for a header that is not declared. `Content-Type` and
`Content-Transfer-Encoding` take no value here. A part whose description requires a
`Content-Transfer-Encoding`, and lists several codings for it without `7bit`, is excluded
(OA32-026).

A part can hold a form or a list of parts of its own, one level deep (OA32-030). In a named member,
an array gives one part for each item, so `{"file": [[1, 2]]}` sends one part `file` that holds two.
Choices inside it go in an object: `{"file": {"partMedia": {"1": "image/png"}}}`. Its headers have
keys such as `/file/0/1`.

Pull describes such a body as an array, and proposes a type for each position with a list. It names
each header that a part without a name declares, and gives the `partHeaders` slot and the input
member that would send it: `part-header-required` where a call is refused without it, and
`part-header-not-given` where it is optional. It adds neither, since the description has no value
for them. A refresh says so again only for a required one that the binding's map has no slot for. This
implementation does not read `multipart` responses.

## Swagger 2.0 preview

`local.openapi-2.0.r3` (`KIND_20`) is an experimental private preview for Swagger 2.0
descriptions, and a partial implementation. The 3.x kinds are unchanged by it, and so are
their [servers](#servers) and [security](#security-selection) rules. It follows no
published binding standard. The conformance totals above state how much of the 2.0 kind's
corpus it passes: no full Swagger 2.0 conformance is claimed.

- **Documents.** The entry document carries the original `swagger` marker, the string
  `"2.0"`. A document that also carries an `openapi` marker is not read under this kind.
- **Source and binding data.** Source data is the `document` and optional `location` of
  [source data](#source-data). Binding data names an exact Paths key at `path` and a
  lowercase `method`: `get`, `put`, `post`, `delete`, `options`, `head` or `patch` only.
  An array `failure` lists exact status codes, such as `"404"`, and holds no ranges.
  An `input` member map places input members in parameter and `body` slots, as in
  [the native request](#the-native-request).
- **Destinations.** The destination comes from the effective `host`, `basePath` and
  `schemes`. Of the declared schemes, `https` is used when present, else `http`, without
  asking. Context can name another declared scheme with `server.url`, such as
  `http://api.example/v1`, or replace the whole base with `server.baseUrl`. A server that
  an operation's own `schemes` declare in a referenced file is used unasked only at the
  origin of the source's `location`, and so is any server of a retrieved description.
  Elsewhere the call asks for it. Where the `location` gives the scheme or host, only
  `server.baseUrl` names another origin (OA20-035). When the
  document leaves one to the retrieval information and that is missing, no origin is
  invented. Server selection, which the host authorizes in its transport, stays separate
  from credential custody: credentials stay keyed by the destination's canonical origin
  ([embedding](#embedding)).
- **Media.** Request and response media come from the effective `consumes` and
  `produces`, where an operation's own list overrides the document's.
- **Bodies.** A sole concrete type in `consumes` is the type a body goes under. Otherwise,
  for every method but PATCH, the one JSON type listed is, or `application/json` where the
  list is a sole `*/*` or `application/*`, is empty, or is missing. A body whose schema
  declares a string needs the binding's `media` there when a type listed carries text, or
  none is listed, and one with `format: binary` when a type listed is not JSON, or none is
  listed (OA20-048). A JSON body is the value, a `text/*` body the string itself, and any
  other the octets of a Base64 string. The types of forms count for nothing, and a body is
  never written as a form (OA20-030). An operation that requires a body and lists no other
  type is not offered (`request-body-form-excluded`). Where `consumes` leaves the type open,
  this adapter's pull writes no `media`. It names the types listed and offers the operation
  without an optional body. It skips the operation if the body is required. An entry listed twice
  counts once, and one that is no media type is passed over beside others. Where it is the only
  entry, a body or form needs the binding's `media`, which then supplies the type (OA20-027).
  When a PATCH
  body's effective `consumes` offers only a range such as `application/*`, a supplied body
  needs a concrete `media`. Electing `application/merge-patch+json` serializes an ordinary JSON
  value. Electing `application/xml` uses the raw codec. The body is a Base64 string whose
  octets already are XML, and they are sent as they are. No JSON object is converted to
  XML.
- **Forms.** `formData` in the native request holds the values of the `formData`
  parameters by name, and in a member map their slots, or `*` for every other member. A
  form goes as the form type `consumes` lists. Where it lists both, a call that gives a file
  goes as `multipart/form-data`, and any other needs the binding's `media`. A pull writes none,
  says so, and leaves out an operation whose every call would need it. Where `consumes` lists
  nothing, the type is `multipart/form-data` if a parameter is a file, else URL-encoded
  (OA20-029). Fields go in the order they are declared, each array under its
  `collectionFormat`. A file is a Base64 string, sent as the part's octets with the name
  its `filename` slot gives, else `blob`, and with the type its `partMedia` entry names, else
  `application/octet-stream`. A line break in a URL-encoded value goes as CR LF. An optional form
  given no field at all goes without content, and `{}` as an empty URL-encoded one. A
  `multipart/form-data` entry with a charset other than UTF-8 is not sent.
- **`Accept`.** The field lists the effective `produces` whether or not a response declares
  a `schema`, and on a HEAD request too. With `responseMedia` it lists that type, and
  `produces` beside an array `failure`. An entry with `q` makes the target unusable.
  An entry that is no media type counts for nothing. A value supplied for an
  `Accept` header parameter is sent in its place until a redirect leaves the
  destination's origin. Later requests carry the field (OA20-032, OA20-041). A required
  parameter with no value is sent as the field, or as `*/*` where there is none, and a pull
  makes its member optional. All of this holds for an array parameter too, whatever its
  `collectionFormat`.
- **File replies.** Where the response a status selects declares a `schema` whose root
  `type` is `file`, directly or through references, the content is its octets in Base64
  whatever its `Content-Type`, in a mapped failure too. `responseMedia` is still compared
  first. Pull writes a Base64 string output and no `responseMedia` when every success is a
  file (OA20-042).
- **Empty replies.** Where that response declares no `schema`, an empty reply is success
  without a value whatever its `Content-Type`, such as an empty `200` labelled
  `application/json`. Content that arrives anyway is read as usual. Where a `schema` is
  declared, or no response is, an empty reply is read by its `Content-Type` (OA20-043).
- **Optional bodies.** Where no type can be chosen for an optional body, or only a form's
  type is listed, the operation stays usable without it, and the call carries no body and
  no `Content-Type`. A supplied body is refused before any request. Pull offers the
  operation without the body and says why, and a refresh leaves an authored body slot for
  its author.
- **PATCH.** A supplied PATCH body needs a concrete `media` election when the effective
  `consumes` lists several patch algorithms, such as `application/json-patch+json` and
  `application/merge-patch+json`, or only a wildcard. An optional body left absent stays
  absent. When a pull refreshes the binding, it never silently substitutes another
  algorithm for the elected one, and it writes no `media` of its own. The types of forms
  count for nothing here too. `[application/json, text/json]` sends `application/json`, the
  two sharing the body parameter's schema. When the effective `consumes` is absent or empty, a
  PATCH body follows the rule for a sole `*/*`: it needs a concrete `media`, which is sent
  as written, and an optional body can be left out. A pull explains the missing media, and a
  refresh keeps an explicit `media`.
- **`readOnly`.** Before any request, once the input is mapped, the call checks only the
  body properties supplied against the body schema's `readOnly`. A supplied property the
  schema proves `readOnly` refuses (`body-unsendable`) and is never silently discarded. A
  schema reference the check needs that does not resolve refuses
  (`parameter-declaration-unusable`) without proving a violation, and work past
  `limits.schema_fact_work` refuses (`description-limit`). This is not general validation.
- **Empty query values.** A query parameter sends an empty value, `name=`, only when its
  effective declaration sets `allowEmptyValue: true` (Swagger 2.0 §6.4.9). An operation's
  declaration overrides the Path Item's in both directions. Without that permission, or
  with `false` or a value that is not a boolean, a supplied empty string refuses before any
  request (`parameter-value-unsendable`), and the message names the parameter and where
  the empty string is in the input. Joined items are one pair, so `[]` and `[""]` need the
  permission and are then sent as `name=`, and `["", "x"]` does not. Under
  `collectionFormat: multi` each item is its own pair, so `["", "x"]` needs the permission
  too. There `[]` writes nothing that would tell it from an absent parameter, so it refuses
  with or without the permission (OA20-024). The permission lets a scalar declaration take no other
  shape. A member map's empty constant refuses every call, and a preflight refuses it
  too. An omitted optional parameter stays omitted, a missing required one still refuses
  (`parameter-required-absent`), and a space, `false` and `0` are values. A pull writes `minLength: 1` on the member's string schema.
  On an array it writes `minItems: 1`, and `minLength: 1` on the items under `multi` only.
  A `multi` array takes `minItems: 1` with the permission too.
  It keeps a larger bound, and leaves `type`, `format`
  and `enum` as declared. A schema admitting no string, such as an `integer` one, is
  unchanged. A later pull reports a changed permission as a stale input. A call through a
  binding pulled before this rule already refuses an unpermitted empty value. The next pull
  reports that binding `stale` with a `breaking` change, proposes the input with
  those bounds, and leaves the binding data as it is. Path and header parameters ignore
  `allowEmptyValue`.
- **One value for one parameter.** A path, query or header parameter that declares no array
  takes a string, number or boolean. A supplied `null`, array or object, an empty one
  included, refuses before any request (`parameter-value-unsendable`). The 3.x kinds read an
  empty one as leaving the parameter out, and Swagger 2.0 does not. A constant holding one refuses
  in a preflight. To leave out an optional parameter, supply no value for it.
- **Arrays outside the body.** A path, query or header array of string, number, integer or
  boolean items is written under its `collectionFormat`: joined with `,` for `csv`, the
  default, a space for `ssv`, a tab for `tsv` or `|` for `pipes`, or in a query one pair per
  item for `multi`. In a path or query each item is percent-encoded once, and so is a
  space, tab or `|` between items. A header carries both as they are. A number is written
  as the canonical numeral of its exact value. Swagger 2.0 defines no escape, so an item
  holding the character that joins the items refuses before any request
  (`parameter-value-unsendable`), a single item included. One string, number or boolean is
  one item (OA20-023). Anything else but an array of them refuses, a `null` included. An empty array is one empty value: an
  empty header field, or `name=` in a query that permits it and joins its items. In a path it
  refuses (`path-segment-empty`), as `[""]` and an empty string do, also where the parameter is
  only a part of its segment. A pull projects
  the array with its items, and does not state the refused character in the schema.
- **An array inside an array.** Each array is joined by the `collectionFormat` at its own depth,
  `csv` by default: `[["a","b"],["c"]]` is `a%7Cb,c` in a query under `csv` with `pipes` in
  `items`. An item cannot hold the character of its own array or of one around it, so an inner
  array of two items refuses under the format of an outer one (OA20-025).
- **OpenAPI 3.x keys on an array.** Any `style`, `explode`,
  `allowReserved` or `content` the declaration also holds is left unread. Swagger 2.0
  defines none of these keys, and the client reads none of them there. The checks of
  the items and of `allowEmptyValue` still apply, a malformed Swagger declaration keeps
  its refusal, and a pull projects the array as it does without those keys.
- **An `Authorization` header parameter.** A value supplied for it takes the place of a
  basic or OAuth 2 credential. Where it supplies only a part of a login beside `{}`, the call
  asks which is meant (OA20-038, OA31-100). A required one without a value takes the credential of
  the chosen login alone ([security selection](#security-selection)). Over HTTP a supplied value
  leaves no bearer token to need, so an OAuth 2 login can then be used.
- **Responses.** An operation without `responses`, or with one that declares nothing, is
  called all the same, and its reply is read by its `Content-Type` (OA20-010). Where
  `produces` lists no media type, no `Accept` is sent, and a pull leaves the output open and
  says so (`response-media-unlisted`).
- **A `Content-Type` header parameter.** The type a body or form is sent with fills it, a
  required one too, and must be one its `enum` lists, as media types compare (OA20-031). The
  parameter chooses no type: a value given beside a body must name the body's type, or the call
  is refused, and one `Content-Type` is sent. Without a body the value is sent as given. A pull
  offers the parameter only where a call can need it: for an operation without a body, or a
  required one beside a body that can be left out.
- **Outside this preview.** Arrays of arrays outside the body are outside this preview. Not
  every security definition is covered.

The `readOnly` check reads exactly this subset of the body schema. Schemas apply through
`properties`, schema-valued `additionalProperties`, `items`, `allOf` and references. Where
`items` is a list, each item takes the schema at its position, and one past the end none.
A reference inside such a list is followed only within its own file, and one to another
file counts as a reference that does not resolve.
A `$ref` stands for its target alone, so a `readOnly` beside it does not count. A
`discriminator` also selects a subtype (Swagger 2.0 §6.4.18.2.1). The selected subtype is
the member of the entry document's `definitions` whose name exactly equals the string the
discriminating property holds in the body object, and it must inherit the discriminating
schema through `allOf` and references. A value that names the base itself, names a
definition that does not inherit it, is not a string, or is absent selects nothing. A
named definition that inherits it through no resolved schema, but through `allOf` or
references reaches a reference that does not resolve, may inherit it there: that reference
is selected in the definition's place and decides the object as an unresolved reference
applying to it does, refusing (`parameter-declaration-unusable`) without ever proving the
definition's own `readOnly` properties. Only the definition a value names is looked up.
Discriminators of a selected subtype select in turn. `readOnly` counts only on a schema a
`properties` entry applies, so a supplied member is refused when such a schema proves it
`readOnly`, under a selected subtype included. A selected subtype whose own root is
`readOnly`, or does not resolve, decides the property holding the object only when the
schema of that property's `properties` entry selects it. Through `additionalProperties` it
decides nothing, just as a `readOnly` there declares nothing. No other keyword is read, and
no value is validated. `definitions` in other resources are never searched. Each
discriminating property is read once per object, and each step of reading the schemas and
the body counts against `limits.schema_fact_work`. A document whose schemas or body need
more refuses with `description-limit`, before any request.

A pull reads the same schemas and reports two kinds of authoring notice on the added or
existing entry of each target whose request body reaches them. Neither changes a status, a
proposal or a call. `discriminator-not-required` names a discriminating schema whose own
`required` does not list its discriminator, a description defect under Swagger 2.0
§6.4.18.1. Its remedy names the schema when the entry document holds it. As recovery, a
call still reads a supplied value. Only a value naming an inheriting definition of the
entry document selects a subtype, and that definition's `readOnly` members are still
refused. A call never supplies a missing value and never removes a member.
`discriminator-name-shared` names a definition name that the entry document and the
resource declaring a reached discriminator both define, when the entry document's
definition inherits the discriminating schema and that resource's definition is that
schema or inherits it. Its `details.entryDefinition` and `details.otherDefinition` give
both pointers, and it says that a value of the name selects the entry document's
definition. Swagger 2.0 does not say which definition an unqualified name means. Reading
it in the entry document follows OpenAPI 3.2.0 §4.1.2.3 and appendix G.3 as later
precedent. Each name gets one such notice, and two definitions whose references reach the
same schema get none. Only the declaring resources' definitions of names the entry
document also defines are read. A body schema the check cannot read within
`limits.schema_fact_work` gets no notice.

A source:

```json
{
  "kind": "local.openapi-2.0.r3",
  "data": {
    "document": {
      "swagger": "2.0",
      "info": {"title": "Parcels", "version": "1"},
      "host": "api.example",
      "basePath": "/v1",
      "schemes": ["https"],
      "consumes": ["application/json"],
      "produces": ["application/json"],
      "paths": {
        "/parcels/{parcelId}": {
          "put": {
            "parameters": [
              {"name": "parcelId", "in": "path", "required": true, "type": "string"},
              {"name": "parcel", "in": "body", "required": true, "schema": {"type": "object"}}
            ],
            "responses": {"200": {"description": "Updated"}, "404": {"description": "Not found"}}
          }
        }
      }
    }
  }
}
```

Binding data that maps `id` to `path.parcelId` and `parcel` to the required body:

```json
{
  "path": "/parcels/{parcelId}",
  "method": "put",
  "input": {"path": {"parcelId": "id"}, "body": "parcel"},
  "failure": ["404"]
}
```

This input:

```json
{"id": "box-7", "parcel": {"label": "Fragile", "weight": 2}}
```

sends `PUT https://api.example/v1/parcels/box-7` with `Content-Type: application/json` and
the body `{"label":"Fragile","weight":2}`. Beyond the `readOnly` check, `parcel` is sent
without validation against the body parameter's schema.

## Invocation details

Hosts can read `Refusal::remedy()` and `OpenApiDiagnostic::remedy()` for the action's kind
and target. Native admission errors expose `Error::remedy()`. Check rejections carry it
under `data.remedy` and pull reports under `details.remedy`. The required members of a
context challenge appear in its schema.

| Kind | Target |
| --- | --- |
| `description` | JSON Pointer relative to the OpenAPI description or the referenced description resource containing the declaration. A member name in it that is a URI is shown without userinfo and with the values of its query masked, so such a target does not find the member by lookup. |
| `sourceData` | JSON Pointer relative to the affected source's `data` value. Prefix it with the pointer to that source's `data` to locate it in the OBI document. |
| `bindingData` | JSON Pointer relative to the affected binding's `data` value. Prefix it with the pointer to that binding's `data` to locate it in the OBI document. |
| `obiDocument` | JSON Pointer relative to the OBI document, for example a held operation, schema, or binding key. |
| `input` | JSON Pointer relative to the call's input value. A slot filled by a member map points into the input that the caller supplies. |
| `context` | JSON Pointer relative to the context object for this invocation. Check `Remedy::target_was_shortened()` before using it. When true, masking shortened the pointer to a containing value. Do not replace that value to repair a member. Otherwise the context pointer is exact. A scheme's name in it can be a URI with userinfo (OA32-022), so do not show it; the message has a form to show. |
| `resource` | Resource URI or authored reference when a retrieval base is missing. |
| `ruledLimit` | Rule identifier for a limit fixed by the kind. The diagnostic names what the limit stops. |
| `implementationLimit` | Path to a host-adjustable member of `Options`, such as `limits.body_bytes`. |
| `implementation` | Feature or representation that requires support from the implementation, including fixed implementation bounds. |
| `service` | Part of the destination, exchange, or response to check with the service. For an unmapped final status, the target names the response's status and any content sent. A redirect that dropped a credential can be the target instead. |
| `retry` | Request that can be sent again after dispatch without a response. |

When `OpenApiDiagnostic::redirect_not_sent()` is true, the earlier request was sent.
Read the redirect status and origins from `response()`. A host that stopped the next
hop can explain its decision. The optional `transport_detail()` contains the
transport's own text and can contain sensitive values.

An empty JSON Pointer identifies the root of the indicated value. A pointer may
identify a member that must be supplied.

Hosts can use `bearer_challenge_has_error` to match an error value in the
Bearer challenges of one or more `WWW-Authenticate` field lines. It decodes
quoted-pairs before comparing the error value.

The adapter reads the delivered bytes itself rather than through the client's
received-2xx JSON read, which refuses duplicate member names and every media type but
JSON. Response acceptance requires affirmative `HeaderDelivery::Complete` and zero
core header omissions, including for empty and non-2xx responses. The client's
received-2xx reads also accept `Unspecified`; this adapter keeps its stricter
policy. The adapter checks cancellation before an execution diagnostic,
so their coexistence still produces `ERR_CANCELLED`. When the host cancelled the exchange
itself, for example at a deadline it keeps, and the outcome still holds the complete response
with no execution error, the call ends on that response under the ordinary rules. It sends
nothing more: a redirect it would follow, or a 401 that would ask for context, ends with
`ERR_CANCELLED`. The caller's own cancellation always does. The client's ordinary read
instead returns the actual diagnostic first; both refuse success. Other execution
diagnostics map to `ERR_EXECUTION_FAILED`, a response that cannot become a value to
`openbindings.openapi.response`, and request construction diagnostics to `ERR_REFUSED`. These mappings expose no arbitrary
diagnostic text or credential material. Upload evidence remains independent.

The adapter constructs finite requests under `Options` limits, enters `Transport::execute`
once for the request and once for each redirect it follows, and never replays after any
outcome. It attaches only the per-attempt credentials the context holds for the
destination's canonical origin, releases each to that origin alone, never sends them to
another origin on a redirect, and acquires or attaches no ambient credentials. These are
adapter guarantees.

A `Transport` implementation must enforce the same restrictions in its HTTP client. It
must not follow redirects itself: the adapter follows them by repeated `execute` calls,
and a host that followed them would bypass the credential rules and the chain limit. So it
disables automatic redirects, ambient authentication and cookie jars, preserves the
prepared target and headers, and reports a redirect as the received 3xx with its complete
header section. It must perform its own capability admission before dispatch, using
`PreparedRequest::invoke` with honest `HostCapabilities` to run the client's strict checks
before the HTTP callback. The adapter does not obtain or check that declaration, and
declarations alone do not prove the underlying HTTP client's behavior. Hosts also own
honest outcome evidence, cancellation and cleanup. A host that refuses a request before
any I/O, by its destination policy for example, reports `Outcome::not_dispatched`, which
refuses the call when it is the first request.

When a supported content decoder rejects a complete encoded body, implement
`Transport::execute_with_report` and call `TransportReport::invalid_content_coding`
at the decoder failure. Return the received status, coding headers and encoded bytes
with `BodyState::Complete` and `Provenance::Wire`. The response diagnostic names
`invalid-content-coding` and points to the service's encoded content. A transport
that cannot remove a coding leaves the report unset. Interrupted or bounded reads,
cancellation and opaque error strings do not establish invalid encoded content.
The closure form of `Transport` takes only the request and cancellation token.
It receives no report handle. A coding left on its delivered bytes receives the
`implementation` remedy for decoding the `Content-Encoding` response field.

The kinds let a request be sent again in two cases only: a request whose method is
idempotent (RFC 9110 section 9.2.2) when no response to it was received, and any request
the protocol shows was not processed (an HTTP/2 `REFUSED_STREAM`, or a stream above a
`GOAWAY` frame's last stream identifier, RFC 9113 section 8.7). A host whose platform
resends only in those cases may admit it with
`PreparedRequest::invoke_with_replay` and `ReplayPolicy::AllowHostManaged`; any other host
disables retries and declares `no_retries`. The adapter itself never sends a request
again. A host-managed resend may have sent the request twice, so after one a 401 to a
method that is not safe asks for nothing: the 401 rule needs the `no_retries`
declaration the outcome records, unless the method is safe.

Content codings are a host duty too. The adapter removes no coding and adds no
`Accept-Encoding` header, since browser and Worker Fetch hosts forbid setting it and the
adapter cannot tell its host. A host sends an `Accept-Encoding` naming only the codings
it removes (`identity` when it removes none), or lets its platform own codings, as Fetch
does, and reports `Provenance::Decoded` or `Provenance::HostDelivered` for bytes whose
codings it removed. The native companion sends `Accept-Encoding: identity` itself; see
[content codings on the native host](#content-codings-on-the-native-host).

Since the client's call-surface redesign, custom hosts use `transport::PreparedRequest` and its immutable
getters. The adapter builds through `RequestBuilder` exact setters and
`advanced::prepare`; SDK JSON tokens never pass through a machine-number projection.
For the native companion, execute the supplied plan with
`dynamic_openapi_client_reqwest::advanced::execute(&client, &request, cancellation)`.
That route applies no configured credential defaults after preparation. Ordinary
native `Client::send` applies configured credentials after eager input setters;
duplicates refuse, and an earlier setter diagnostic takes precedence. The adapter
continues to supply only selected per-attempt credentials before preparation, so
this ordering change does not alter its credential selection or wire headers.
Retaining a callback's owned `PreparedRequest` now retains its operation and source
graph; release it after extracting needed transport facts. A cloned body Arc alone
does not retain that graph.

**SSRF:** server URLs come from the OpenAPI document, and redirect locations from the
server. A host invoking untrusted documents must restrict destinations, applying policy
at every request, including each redirect the adapter follows, which reaches
`Transport::execute` as a new request, and at every network hop after DNS resolution,
including proxy connections. A host refusal at any hop completes the call unsuccessfully.
Declared-server membership and the origins credentials are keyed by do not authorize
access to a destination or network range. Destination policy remains a host duty even for an
anonymous operation.

## Authenticated calls

The private kinds support HTTP bearer and Basic credentials, `oauth2` and
`openIdConnect` access tokens, and API keys declared in headers, queries and cookies. The
application supplies already obtained credentials in the attempt's context, under the
canonical origin of the request's destination, then the scheme name; it owns acquisition,
storage, trust, TLS and transport policy. The adapter never logs in, refreshes, retries,
verifies token claims, or caches credentials.

```json
{
  "security": ["ServiceToken"],
  "credentials": {"https://api.example.test": {"ServiceToken": "application-supplied-token"}}
}
```

Admit this value with `Context::try_from` and pass it with
`OperationRequest::with_context` or `BindingRequest::with_context`. Ordinary operation
inputs remain the native request or what the member map takes from them. Neither the OBI
nor a pull needs or stores secrets.

- **Where a credential goes.** A credential is read only from the entry for the
  request's actual destination origin, computed after server election, variable
  substitution and relative resolution, and it is placed only on requests to that origin,
  redirects included. No source or binding data can direct it elsewhere. The client
  releases each credential to that origin alone and checks the actual request target
  against it. Credentials for other origins in the same context are never read for this
  call. Origin binding is not authority: a changed binding or document can still use a
  stored credential at its origin for another path or method, so applications key kept
  credentials narrowly and review a binding before supplying them.
- **Canonical origins.** Keys compare as exact strings with the destination's canonical
  origin ([servers](#servers)). A key that is not a canonical origin, such as
  `https://api.example.test/`, `https://api.example.test:443`, `https://API.example.test`
  or `https://api.example.test/tenant-a`, refuses before any request rather than counting
  as absent, so a misspelled origin never lets an anonymous alternative run in its place.
  A canonical origin of another scheme, such as `wss://`, is a key the kinds can read.
- **Forms.** An API key, an http bearer token and an `oauth2` or `openIdConnect` access
  token are each a string; HTTP Basic is `{"username": <string>, "password": <string>}`
  and nothing else. A credential for the destination whose value is not its scheme's form
  refuses before any request. A header API key must be an HTTP field value and a cookie
  API key cookie-octets (RFC 6265 section 4.1.1, so not in double quotes), each sent
  unchanged under its declared name; a query API key is a pair after the query
  parameters, encoded as query values are. A bearer or access token must be an RFC 6750 `b64token`, sent as
  `Authorization: Bearer <token>`. Basic normalizes each string to Unicode Normalization
  Form C, and the client joins them as `username:password`, encoded as UTF-8 and Base64
  (RFC 7617 section 2); a user name holding `:`, or either string holding a control
  character, refuses. The adapter does not judge whether a server will accept a
  credential, and acquires no token.
- **Bearer tokens and transport.** For HTTP, set `Options.direct_loopback` to
  `DirectLoopback::Origins` with the canonical origins the host guarantees, or to
  `DirectLoopback::Every` when the guarantee covers `localhost`, all of `127.0.0.0/8`,
  and `::1` on any port. The host reaches those origins using only loopback addresses and
  no proxy, including on redirect hops. For `localhost`, this includes resolving it only
  to loopback addresses. `DirectLoopback::None` is the default and leaves HTTP bearer
  alternatives unusable. API keys and Basic can travel in clear over HTTP.
- **Challenges.** A challenge asks for each credential under the destination origin, as
  a `writeOnly` string, or for Basic as an object with a plain string `username`
  and a `writeOnly` string `password`. An API key's description names the declared header,
  query parameter or cookie. An `oauth2` or `openIdConnect` scheme carries the
  context interface's `oauth2` annotation, with the requested scopes and their
  descriptions. For authorization-code sign-in it gives only an `authorizationCode`
  flow's own `authorizationUrl` and `tokenUrl`, never a pair assembled from an implicit
  flow and a client credentials or password flow (OA31-131); a scheme whose single flow
  is another kind gives only that flow's URLs. A declared `refreshUrl` and OpenID
  Connect's `openIdConnectUrl` (as `metadataUrl`) can also appear, and a lone OpenID
  Connect scheme remains eligible through discovery. When several `oauth2` or
  `openIdConnect` schemes of the elected alternative share one bearer credential, the
  challenge asks for it once, keeping every scheme name and required scope. It gives
  acquisition URLs only when one `authorizationCode` flow declares all those scopes and
  both URLs, and every such scheme shows the same authority can issue the token: each
  resolved authorization URL among them, path included, must equal the declared
  authorization URL, and each resolved token URL the declared token URL. An implicit
  flow at the code flow's authorization endpoint agrees; one at another path does not.
  An unresolved external source or OpenID Connect authority fails the inference, and a
  shared host is not enough. Without that evidence the annotation keeps the `oauth2`
  marker and the scopes but no acquisition URLs, and the challenge tells the caller why
  rather than guessing an endpoint or dropping a scope. Supplied tokens, renewal through
  a token's original grant and destination checks are unchanged; each alternative is
  inferred on its own, and no scheme takes a distinct role. Each relative endpoint
  resolves against the elected server URL, including its path, expanded variables or a caller's `server.baseUrl` (OA31-088
  through OA31-091). A relative server URL first resolves against its document base.
  Server election must succeed before a credential challenge can supply endpoints.
  A flow that lacks a member its edition requires gives no URL. The question for the token
  then says where the flow is and what it lacks, and a pull adds `oauth-flow-unreadable`. The
  same holds for an OpenID Connect scheme without a valid `openIdConnectUrl`, for which a pull
  adds `openid-url-unreadable`. A given token is sent all the same.
  A credential challenge carries absolute HTTPS URLs and HTTP
  URLs on `localhost`, `127.0.0.0/8` or `::1` (OA31-102). A lone scheme declared in a
  resource obtained by reference, which is live input, still gets no annotation.
- **`security`** is an exact set of source-declared names with no duplicates and no
  ordering requirement. It is needed where the target has several logins: without it, only
  a single login or the anonymous alternative is used, as
  [security selection](#security-selection) describes. All schemes in a chosen alternative apply together. Unselected credentials
  are never forwarded. Equivalent duplicate alternatives share a choice; there is no
  fallback to another choice after failure.

A followed redirect keeps the credential only on the request's own origin; on another
origin it is removed, as [redirects](#redirects) describe. A preflight predicts the
credentials a call would ask for, but does not prove the server will accept them.

Whenever the adapter reads the context, it first admits the **whole encoded context**
under `Options.context_bytes` (default 64 KiB), including unrelated fields. The SDK admits
no context that repeats a member name at any depth, so none reaches the adapter, even
through a direct call of its hook. Every invocation that gets as far as choosing its
server reads a supplied context, since `server` applies even with one server, so secured
and unsecured operations agree; an unsecured operation still reads no credentials. Public
security metadata and incrementally constructed challenges are bounded by
`result_bytes`. The generic invocation facade separately applies `max_error_bytes`: an
oversized portable error becomes `ERR_EXECUTION_FAILED`, with zero host entries in this
path, under its existing behavior. No truncated challenge is offered as a usable subset.
These are implementation policies, not requirements imposed on generic interfaces.

This implementation holds no client certificate, so an alternative naming a `mutualTLS`
scheme is unusable (OA31-098) and disables only that alternative; an operation whose
every alternative is unusable, one of them only for that reason, is reported
implementation-unsupported (`openbindings.openapi.security-unimplemented`), since an
implementation holding a certificate could call it. A host's own transport must not present
one either, since the adapter cannot see it (OA31-100). In 3.0 and 3.1, a name no security scheme of the entry
document answers to (OA31-022), which the client lists as the alternative's undefined
schemes, likewise makes only its alternative unusable (OA31-023, OA31-098). An http scheme other than basic and bearer, which
the kinds exclude (OA31-132), makes its alternative unusable (OA31-098) and disables only
that alternative. When every alternative names an excluded scheme, pull reports
`excluded` under OA31-098 and OA31-132 (`openbindings.openapi.security-scheme-excluded`).
At invocation, `security-scheme-excluded` has class `unusable` because the operation
has no usable security alternative (OA31-100, Q176).

A malformed scheme (OA31-023) disables only the alternatives that need it.
OA31-098 also rules out an alternative when different credential forms compete
for one field, an API key name falls outside HTTP token syntax, or an API key
uses a [header the kinds reserve](#fields-the-kinds-set). Header names compare
without regard to ASCII case. A literal query pair in the Paths key can supply
a declared query parameter of the same decoded name and thereby its API key
(OA31-091). Without that parameter, the pair blocks an alternative that needs
the key.

When these defects or limits rule out every alternative, pull reports the
operation as `excluded` under OA31-098
(`openbindings.openapi.security-alternative-unusable`). The message names
the alternatives in document order and explains what stops each one. If
each alternative needs a query key blocked by the name or literal pair rule,
the remedy identifies OA31-098 as a `ruledLimit`.
Other supported operations survive.
Missing runtime credentials are not schema loss or a reason to exclude an otherwise
supported operation; a pull reports no runtime prerequisites, which the call's
challenge describes.

### What waits on the client

Some rules of the kinds cannot be applied in full until the pinned client changes. Where
the adapter could send a request the kinds would not, it refuses instead, which the kinds
allow; but for the rare shapes named below, none of these leaves a request unrefused that the
kinds would refuse. A followed
redirect's next target is no longer among them: the pinned client resolves `Location`
against the target URL with the URL Standard's parser (`url::Url::join`) and sends its
serialization, without the fragment, as the kinds do (OA31-114).

- **Multipart parts.** Under OAS's default the client chooses a part's media type from the
  schema it selects for the part, and by the value's JSON type only where that schema's
  `type` decides none. It selects otherwise than the kinds in four places: where a
  property's non-null types agree on one row of the default table, which then decides
  even for a value of another JSON type, where the kinds go by the value (OA31-078,
  OA30-016); for an array member's items it reads the property's `items`, whatever the
  property's `type`, where the kinds take a property not typed `array` for each item
  (OA31-080); for a member `properties` does not name it reads `additionalProperties`;
  and it reads a 3.0 `type` that is not one name, and a `type` naming only `null`, as
  declarations it refuses, and selects nothing in a 3.1 body schema with
  `patternProperties` or `unevaluatedProperties`. The adapter reads the same schemas'
  own `type` and refuses a part whose media type the client would choose otherwise,
  before any challenge, and a pull does not offer a multipart body it refuses whatever
  the value. For a 3.0 `type` that is not one type name the adapter writes the body itself
  ([request media](#request-media)). The client would need to take the part media type the adapter elects
  whenever no `contentType` is declared. It also reads a fact of the body schema for
  every media-branch member, and of each part's schema whatever its media type, and
  reads none of a schema holding `allOf`, `anyOf`, `oneOf`, `not`, `if`, `then` or `else`
  or of a `false` schema. The adapter frames composed property and item schemas
  under OA30-017 and OA31-079. The client
  follows a 3.1 `$dynamicRef`, which the adapter does not read. Its schema index refuses
  each such schema, the body schema included, that is not a schema node (an object, or in
  3.1 a boolean) and, in 3.1, one holding `$schema` where no resource begins, or where one
  begins (at the body schema or beside `$id`) naming a dialect it does not read, which is
  any but JSON Schema 2020-12, OAS 3.1's two and OAS 3.2's, an `$id` that is not a string
  naming a URI reference with no user information and no fragment, or an `$anchor` or
  `$dynamicAnchor` that is not an anchor name. Under a concrete form key the client's
  description already refuses such a body schema, so only a range key reaches it. It reads each Encoding Object it applies, and its
  `headers`, as an object. The adapter refuses each of these before any challenge, an Encoding
  Object for any member, and a pull does not offer a required body holding one and offers
  an optional one without its body; a member the schema does not declare, for which the
  client reads such a schema, is refused when sent, so a schema declaring no member then
  offers no body. The client takes
  a part in UTF-8, or a `text/*` part in US-ASCII, and frames a body only in UTF-8, so a JSON
  part whose media type names `charset=us-ascii`, and a body whose
  `multipart/form-data` media type names any charset but UTF-8, refuse here before any
  challenge too, and a pull does not offer a multipart body declaring either. Its parser
  refuses a part `contentType` that names a parameter twice or holds a `*` inside its
  type or subtype, which RFC 9110 admits, and its coding fact reads a 3.0 `format` that
  is not a string as an invalid declaration of any part; such parts refuse here before any
  challenge as well. One refusal here goes beyond the client's, which the kinds allow: a
  3.0 part schema with a `nullable` that is not a boolean and no `type`.
- **Rare shapes of `anyOf` and `oneOf` in a 3.2 form.** The client reads three shapes otherwise than
  OA32-020, and the call is sent. Declare the type, or the `items`, outside the `anyOf` to avoid them.
  Where every entry admits an array and one has no `items`, the rule takes no item schema, and the
  client takes the other entry's: under `{"anyOf": [{"type": "array"}, {"type": "array", "items":
  {"type": "object"}}]}` the item `"a"` goes out as JSON, not as text. Where only `items` in an
  `anyOf` describe an array's items, and state no type, a coding they declare is applied: with
  `{"anyOf": [{"type": "array", "items": {"contentEncoding": "base64"}}, {"type": "null"}]}` an item
  goes out as encoded text. So does a string whose coding stands in an entry whose own `type`
  contradicts an `anyOf` inside it. A pull's note on encoded text follows the rule in all three, so
  it is missing where the client applies such a coding.
- **A schema whose `anyOf` or `oneOf` refers back to it, in a 3.2 form.** With an entry such as
  `{"$ref": "#/components/schemas/A"}` inside `A` itself, and no type beside the `$ref`, OA32-020
  leaves open whether the keyword is ambiguous. The client sends such a field. This adapter refuses
  it as `notSupported`, and a pull leaves out the body and reports `request-body-not-sendable`. State
  the type beside the `$ref`, or leave the entry out, since it adds nothing. A schema that refers
  back to itself through `items` or `additionalProperties`, or through `allOf` alone, is sent.
- **A `*` inside a media type token.** The client's media parser refuses a type or subtype
  holding `*` other than a range's own, which RFC 9110 admits. A declared request key or a
  part `contentType` such as `application/x*y` is ineligible as a concrete type (OA31-033),
  and a pull does not write it. A binding's `media` holds no `*` at all (OA31-024), so one that
  does is binding data the kind does not admit (`binding-data-invalid`).
- **Schema fact work in a 3.0 multipart body.** The client plans a multipart body's parts
  within one `limits.schema_fact_work` budget, and under the 3.0 kind each fact it reads of
  a part's schema charges the length of that schema's `format`. The adapter does not model
  the client's fact engine, so a contrived document whose part schemas carry `format`
  values thousands of characters long, over many parts, can meet a challenge and then be
  refused (`body-unsendable`). Only that document's callers meet it, and nothing is
  sent.

## Description and source checking

`describeKind` returns, for each kind, an overview, the schema of its source data, the
schema of its binding data, and one disclosure each for its check, its pull and, with a
transport, its call. All three disclosures say `executes: false`: a check and a pull read
the embedded or host-supplied entry document and the configured resources, and a call reaches a service the
document declares. The overview names the context members a call reads and what each
does: `server.url`, `server.variables`, `server.baseUrl` where the host accepts a caller's
base URL (the way to a service whose sole declared server is wrong or a placeholder),
`security` and `credentials`. The call's disclosure also says that a server variable the
document declares without `enum` takes the caller's value at `server.variables`, so the
caller can choose the host ([destinations](#embedding)). The source data schema describes `document` (a JSON object whose
`openapi` names the kind's minor version, or a string of JSON or YAML text) and
`location` (an absolute URI with no fragment), at least one of them, as an `anyOf` of
`required` clauses. A binding requires `path` and a method selector. In 3.0 and 3.1
the selector is a lowercase `method`. In 3.2 use exactly one of `method` and
`additionalMethod`, the case-sensitive token under `additionalOperations` (OA32-013).
The schema also describes request `media`, form member `partMedia`,
in 3.2 `querystringPartMedia`, `arrayFormat`,
success `responseMedia`, `input` and `output` each as a member map or a JSONata string, and `failure` as
distinct 3xx, 4xx or 5xx response keys or a JSONata string. Both schemas are closed but for members
beginning `x-`, matching what the kinds admit. The schema does not check a JSONata
string's syntax. A call and a pull do.

A host displaying a pull can ask `OpenApi::receiver_notice` for a separate,
bounded summary of OpenAPI 3.x callbacks and webhooks. Pass the same kind,
source data and a byte allowance from the host's remaining budget. A cached
reading can be reused. The checked pull, its edits and its size are unchanged.
A missing notice provides no evidence about receivers. In version 1 details,
`complete` describes only the discovery walk. The arrays `declarations`,
`methods` and `deferred` use indices local to this reading. A method says
nothing about contract compatibility, registration or delivery. No URL is
evaluated. Use `OpenApi::receivers` for local inspection of the underlying
sites, treating expressions and all other source text as untrusted.

A source check analyzes the proposed source exactly as a pull or a call would, without
any request, and returns `{kind, data}` with the data exactly as proposed and no
description. It never copies the request's context. Data outside the kind, such as a
document of another OpenAPI version, and forms this implementation does not support are
rejected with `openbindings.openapi.<code>` and a fixed message that tells the two apart; an exhausted budget or unreadable supplied resources are operational
failures, and cancellation stops it, inside the client's own parsing, graph building and
operation description as well as between the adapter's steps. A client budget exhausted while admitting the entry
(`document-limit`) or describing an operation (`description-limit`) stops the analysis
as such a failure; it is not a verdict on the source or the operation.

## Pull and scope

A pull reads one source of either kind and returns additions to the original document and
a report; it changes neither the document nor the source and sends no request. The kinds
fix only the inventory: a source's targets are the Operation Objects under the entry
document's `paths`, webhooks never, and an operation with callbacks is a target. How a
target is offered is this implementation's projection, described here. Each target it can
represent is offered as a natural operation that runs with no evaluator: a closed input of
the parameters' own names and `payload`, a binding whose member map places those members in
the request, an output from the success responses, and the schemas both refer to.

With a draft-aware SDK, in-process invocation reads the selected binding and
source from the supplied proof. Keep that proof to locate their authored data.
The provider does not infer an OpenAPI retrieval URI from a native address.
Pull cannot assign proposals to referenced operations, sources or bindings.
A direct provider call returns `native-reference-pull` for those entries. The
checked SDK can refuse earlier, before calling the provider.

### Keys and metadata

Operation keys are computed over every operation the source enumerates, including
implementation-unsupported ones, so a change in what this implementation supports
moves no other operation's key, and no key depends on document order. A non-empty
string `operationId` that no other enumerated operation shares (exact comparison)
supplies the key. It is kept exactly when it matches the generator's portable key convention
`^[A-Za-z0-9_][A-Za-z0-9_.-]*$`; otherwise every character outside `[A-Za-z0-9_.-]`
becomes `_`, and `_` is prefixed when the result starts with `.` or `-`. Case never
changes. Without a usable `operationId`, the key is derived: the lowercase method,
then each non-empty segment of the exact Paths key, joined by `_`. Each segment drops
template braces, replaces characters outside `[A-Za-z0-9_-]` with `_`, collapses runs
of `_` and trims them from both ends; a segment left empty contributes nothing.
`GET /tasks/{id}/comments` gives `get_tasks_id_comments` and `GET /` gives `get`.
A unique `operationId` kept exactly is the key whatever else claims it: another
operation whose key, sanitized or derived, would equal it takes the suffix instead.
Operations that would share any other key each take their derived key, `_`, and the first
8 lowercase hexadecimal digits of the 64-bit FNV-1a hash of the UTF-8 string
`"{lowercase method} {exact Paths key}"`. A suffixed key that still collides uses all
16 digits. One that collides even then has no key: the pull omits it as
implementation-unsupported with `openbindings.openapi.operation-key-unresolved` and no
`item`. An added operation whose projected key differs from its `operationId` as written says why, as a
loss its entry discloses, `openbindings.openapi.operation-id-not-used`: the identifier
does not fit the key grammar, another operation declares it too, or its key is another
operation's too. No aliases are generated. The binding key is the operation key, `.` and the
source key, `getTask.tasks`, so a second source can bind the same operation. Generated
keys are author-owned and may be renamed consistently.

The source-puller request can supply `keyPrefix`. In Rust, use
`openbindings_source_pull::PullRequest::new(document, source).with_key_prefix("billing_")?`.
The adapter prefixes the generated operation, schema and binding keys before comparing
offers or checking conflicts. A binding for a new operation names its prefixed key, and
each generated schema reference, including nested references, names its prefixed target.
This kind's binding `data` names the HTTP target and request slots. A value written into
a constant slot keeps its literal content.

An omitted entry's `item` names the prefixed offer. Its `existing` label keeps the
document's own key as a JSON Pointer token. In draft input locations
(`existing`, `through`, `references`, `alsoIdentifies`), encode `~` as `~0` and
`/` as `~1`. Thus `operations/a/input` names a slot and `operations/a~1input`
names an operation. Entry-only selectors use the literal key after the
first slash. These spellings agree on all earlier draft keys. Existing bindings are still matched by their HTTP target, and a
schema proposal follows the corresponding reference under the document's curated name.
Supply the same prefix on later pulls of that source. The SDK rejects empty prefixes;
the adapter refuses a supplied prefix outside the generator's portable key convention
with `key-prefix-invalid` before reading the source.

An offered operation carries metadata from the Operation Object's own fields, never the
Path Item's. A non-empty `summary` and `description` become the `description`, joined by a
blank line; either alone is used as is. `deprecated` is carried only when it is `true`.
String `tags` are carried in order without duplicates, and omitted when none remain.
`idempotent` is never set, and `externalDocs`, examples and extensions are not carried.

### Input and binding data

The input is a closed object (`additionalProperties: false`). Each effective parameter is
one member under its declared name, required as declared, its schema carried as the
schemas below are, with the parameter's `description` and `deprecated: true` as
annotations. A name two locations share is qualified by location for the later one only,
in native request order (path, query, header, cookie, then querystring in 3.2).
A path `id` stays `id` and a
query `id` becomes `query_id` (then `query_id_2` should that be taken too); a parameter is
never renamed because of another's qualified name. A declared request body is the member
`payload`, required when the Request Body Object is, and a parameter named `payload` is
qualified beside it. A whole query declared with `content` remains a caller input
even when its text schema permits only one string. For a required parameter that
takes its value from the caller and declares its schema at the parameter level,
pull can fill the slot with a constant. A `const` (3.1 or 3.2) or a single-item
`enum` supplies the constant if a call could send that value.
An example is a fixed `api-version`. A value a call would refuse, such as
`null` for a required parameter or an empty string for a path parameter, stays a member,
and so does every constant of a schema in a dialect this implementation does not read.
The `parameter-bound-as-constant` disclosure names each required parameter the binding
supplies. It gives the constant value through 256 bytes of JSON and its encoded byte
length for a larger constant.
An optional parameter whose value could not be sent under the kinds, such as a header
named `Host` or a query parameter whose style combination OAS marks `n/a`, is left out and
disclosed. OpenAPI's
own `Accept`, `Content-Type` and `Authorization` header parameters are not effective and
never appear.

To use a required object payload's own members as the operation's input, write
`"body": "*"` in the binding's input map. Pull keeps this authored map and judges the
operation through it (§14 of the OpenAPI 3.1 kind). The body gathers every input member
that no parameter slot names.

The binding data is `{path, method, input}`, `input` being the member map that places
each member: `{"path": {"id": "id"}, "query": {"id": "query_id"}, "body": "payload"}`, with
`{"const": ...}` for a constant slot and `{}` when the target takes nothing. Except where
the [request media](#request-media) rules reserve the choice to the author, `media` is
written only when the kinds' media rules would not choose a request media type: then the
first concrete declared key that can be sent, a JSON type before a form-urlencoded,
multipart, text or any other type, passing over a form no body is offered under and text
in a charset other than UTF-8 or US-ASCII, which cannot be sent (OA31-074); and then
a range, `*/*` or `application/*` as `application/json` and `text/*` as `text/plain`. A
form-urlencoded body is offered unless this implementation sends nothing under it, whatever
its members, for example when the Media Type schema reference cannot be resolved, or
in 3.1 when a referenced property has an unsupported dialect or conflicting types. A multipart body can contain encoded text and form members with a choice of media. Pull names
the coding and its transfer header, with the two exceptions [above](#request-media), or proposes a `partMedia` entry for the member. It checks
the names, styles and form schema before offering the body. Another `multipart` type, which the
kinds before 3.2 exclude, is never written for them. A
target whose required request body nothing can choose media for is omitted as
`request-media-unchosen`, or `request-media-unusable` when a declared key makes the body
unusable, or `request-media-unimplemented` when a key the client cannot read stands in
the way, or `request-body-dialect-unsupported` when every key it declares
that could carry the body, such as both `application/x-www-form-urlencoded` and
`multipart/form-data`, needs a dialect the adapter cannot inspect. For this check, a range
a binding's `media` may apply counts, such as `multipart/*` or `image/*`, and a `multipart`
type the kinds exclude does not. A binding naming a media type is still called; an
optional one is left
out of the input and the binding and disclosed as `request-body-not-sendable`. When the
kinds' own choice is a form
no body is offered under, the only key declared, a required body omits the target as
`form-body-unimplemented`, as `request-body-dialect-unsupported` for an unsupported dialect, or under the form rule that
makes the body unusable (`form-body-non-object` under OA31-073 when the schema excludes
objects, `form-body-non-array` under OA32-042 when it excludes the array that parts without names
need, `form-content-type-unusable`,
`form-part-unsendable`), and an optional one is left
out of the input and the binding and disclosed as `request-body-not-sendable`. The pull's choice and its projection ask the
one test the content writer answers, and a call and a pull's repair proposals check a
binding's member map and `media` through one test too. The `payload` member's schema follows
the chosen media type's row of the content table: a JSON type's schema, a form's object
schema, a string for text, and a string with `contentEncoding: base64` for any other type.

The adapter's pull chooses the first concrete type in a multipart member's `contentType`
list and writes it in `partMedia`. The `part-media-chosen` disclosure names the member,
the choice and the other declared types. An author can change the choice, and pull keeps
a matching authored entry on refresh. A range-only declaration needs an authored choice
when that member is sent. Pull offers a body with an optional range-only member when
another member can supply a part. The `part-media-required` disclosure names each member
that a call cannot send without a choice, and its remedy is the `partMedia` entry to
write. Under 3.2 that includes a member which only its Encoding Object names.
With a matching entry, pull can propose the body schema and its input map even
after a template or operationId move. A remaining projection failure identifies the
unsatisfied choice or form constraint. If one
selected member disappears, a proposal carries its choice to a single newly named
member with the same projected schema that accepts the choice. The proposal names
any authored choice it moves or drops.

The adapter's pull leaves `Accept-Encoding` and `Content-Length` parameters out of the
input and member map. Pull reports an optional one with `parameter-not-sendable`
(OA31-104), and says the request supplies a required one.

In a form's object schema, a member sent as octets, such as a 3.1 property schema without
`type`, a `string` with `format: binary` in 3.0, 3.1.0 or 3.1.1, or a member whose `contentType` is in the
content table's last row, is projected as that Base64 string, and an array of them as an
array of such strings, since its value is the canonical Base64 of the octets sent.
In 3.1, pull gives the legacy binary note when a string schema with `format: binary`
or `contentMediaType` takes the `text/plain` default. The same rule applies to
the item schema of an array.

### Output

Pull writes a concrete `responseMedia` from the exact 2xx and `2XX` responses, using
`default` to choose the media only when those responses offer no content. Pull projects
the matching success schemas. When a response offers several media, pull omits
`responseMedia` if every success representation gives exactly the same projected schema
and reads content the same way. In that case an existing selector matching one of
those media under OA31-105 makes the binding stale, including when the selector
omits a declared parameter. Pull proposes removing the selector, and
an author can decline the proposal to retain the narrower selection. When the outputs
differ, pull keeps an authored selection matching a declared success media.
Where a choice is needed, pull prefers application/json, then other JSON, then in 3.2
JSON sequences and event streams, then text, then bytes, breaking ties by canonical
spelling. When pull selects among several
success media types, `response-media-chosen` names its choice and the alternatives.
If the only success content key
is `*/*` or `application/*`, pull selects `application/json` when each schema under
that key declares an object, array, number, integer or boolean type, including through
a reference. The type may also admit null. A schema that admits a string, an empty
schema or an absent schema leaves the output untyped, with a loss in the report.
Other sets of ranges leave the selector absent.

The output comes from the documented success responses: each exact 2xx code in
ascending order, then `2XX` or a `default` that can cover a remaining 2xx status. Each response's
media keys give what the kinds' response reading (OA31-121) yields. In 3.2 a JSON
sequence projects one output value per record, which the projected `itemSchema`, and the
plain `items` of a whole-sequence `schema`, constrain. What that
`schema` says of the whole sequence, such as `minItems`, constrains no single value, so it
is left out and reported as `sequence-constraints-not-projected`. An event stream projects
one output value per dispatched event, which the projected `itemSchema` constrains. Its `schema` describes the whole stream, not an array of events,
so nothing of it, `items` included, is carried into an event, and any constraint it states
is reported the same way. In the other kinds a new binding gives a JSON sequence or an event stream
as one value, and `response-given-whole` says how to get each record or event instead. Pull
keeps an authored `responseRecords` and leaves the operation's output as the author wrote it,
since the description does not say whether its schema describes one record or the whole
content. Other representations follow
the ordinary media rules. A JSON type (`application/json`, `text/json` or any
`+json` subtype) uses its schema and admits any value without one. A `text/*`
type or another type with a `charset` parameter, including a non-sequential
form or multipart type, projects as `{"type": "string"}`. Other supported
types project as `{"type": "string", "contentEncoding": "base64"}`. Without a selection, a media range gives any value, since
the types it matches include a `+json` subtype and types with a `charset`, whose content
is read differently. A 204 or 205, and every response to HEAD, contributes nothing, so an operation
whose successes carry no content has no output. One schema is the output; several distinct
ones are an `anyOf`. No `failure` mapping is written: a declared error response is an
outcome a binding may later map, not part of the output, and is not reported as a loss.
When `default` contributes alongside declared 2xx responses, pull reports
`default-success-response`. If `default` supplies the entire output beside a declared 2xx
response, pull reports `default-only-success-response`.

### Schemas

Every schema a reference reaches is relocated under the document's `schemas` and the
reference rewritten to `#/schemas/<key>`: a component under its own name, made to fit the
key grammar; a whole resource under its file name; anything else under the last name in
its pointer, `_2` and so on resolving a clash. The entry document's components claim their
names first: each name already in the key grammar is its own key, then the others, made to
fit, claim theirs in the order of their pointers, so neither depends on document order.
Other schemas claim theirs as projection reaches them, which follows document order.
For ordinary properties, request schemas under 3.1 and 3.2 keep `readOnly` properties
with their annotation and remove their names from `required`. Under 3.0, request schemas
omit those properties. Response schemas omit `writeOnly` properties and their requirements.
A schema that changes directly or through a reference can get a `<key>-Input` or
`<key>-Output` copy.

In 3.1 and 3.2, pull preserves property requirements inside the tests for
`oneOf`, `anyOf`, `not`, `if` and `contains`. For example, a test requiring an integer
`id` marked `writeOnly` still fails on an empty response object. That object passes
the negation of the test. It fails a choice between that test and another requiring
a string `id`. Earlier pulls could give the opposite answers. Compare both inputs
and outputs before adopting a new description for an existing operation.

Pull suppresses samples and defaults from properties it would otherwise omit.
References in these checks can use separate copies with suffixes such as
`-InputCheck` and `-OutputGuard`.
When a nested resource declares a schema dialect pull cannot interpret, pull reports
the loss and leaves its contents unconstrained. The enclosing schema can still
require the property.

No `$id`, `$anchor`,
`$dynamicAnchor`, `$schema`, `$defs` or network reference is ever written, and OpenAPI's
`discriminator`, whose mapping holds OpenAPI references, is left out. Pull writes a Schema Object's `example` in the 2020-12 `examples` array.
If the array already exists, pull appends the sample only when it is new.
OpenAPI 3.0 schemas are written as JSON Schema 2020-12: `nullable: true` beside a `type` adds `"null"`,
boolean `exclusiveMinimum` and `exclusiveMaximum` take their numeric form, a Reference
Object's siblings are dropped, and keywords 3.0 does not define are not written, so none
gains a meaning it did not have. What cannot be carried is left out and the addition
discloses it as `openbindings.openapi.schema-not-projected`: a reference that does not
resolve here, a dynamic reference that needs runtime scope, a schema in a dialect other
than OAS 3.1's or JSON Schema 2020-12 (written as `{}`), or a keyword value JSON Schema
2020-12's meta-schemas reject. Pull translates legacy pattern escapes such as `\_` to
`_` when they mean the same thing in Unicode mode. When it cannot preserve the
pattern it leaves it out and names the `pattern` pointer. What is written never admits less
than the source does: where a part left out would make the keyword that holds it, or one
beside it, admit less, as in `not` or `properties` beside `additionalProperties`, that
keyword is left out too. A `oneOf` with such a branch asks for exactly one match only among
its other branches. A schema whose only content is such a reference is written
as `{}`, which every value satisfies, so the projection claims nothing the source does not:
the kinds read the request by each value's own JSON type and a response by its media
(OA31-121), and a response schema is not among a target's dependencies (OA31-023).

Other disclosures, each once per addition unless it says otherwise: `response-headers-not-projected` when the
success responses declare headers, which no output carries; `response-schema-not-projected`
when a string output cannot carry the full success schema (a plain string alone needs no
warning), or when a media range leaves the output open;
`callbacks-not-represented` for an operation's callbacks; `parameter-not-sendable` for each
parameter left out because its value could not be sent, naming it, with `details` holding
its `in`, `name` and rule. For a required parameter whose parameter-level schema allows
only a value a call would refuse, such as `null` or an empty path segment,
`parameter-constant-unsendable` explains why the value stays a member.
Other disclosures include `parameter-range-reading` for each parameter whose content
range is read as `text/plain`; `cookie-header-placement` for a header parameter named
`Cookie`, whose value goes first in the field; `content-coding-values` for a
`Content-Encoding` parameter, which must be `gzip` or `identity` with text, JSON or form
content; `form-member-octets` for each form member that takes Base64,
with the Base64 text in a URL-encoded field and the decoded bytes in a multipart part; `schema-not-projected` also for
a text request body whose schema says more than that it is a string; `request-body-not-sendable` for an
optional request body left out because no body could be sent under its form, or under any
media it declares; and `server-base-url-required` for a target whose every effective server
names a scheme the kinds exclude (OA31-093), offered because a base URL of the caller's own
(`server.baseUrl`) reaches it, which a call without one refuses rather than asks for.

A disclosure says what pull did or what a caller should know. It carries `details.remedy`
for a declaration to correct, binding data or context to supply, or the text format check
below. A parameter or optional body left out by a kind rule, such as `Content-Length`
(OA31-104), carries none, and one whose declaration is malformed does.

When the message asks you to check a text parameter's format, the `description` target
identifies the schema to compare with the service's actual format. Change that declaration
only if it misstates the format. The kind can write strings, numbers and booleans as text
parameter content (OA31-063).

When a success response declares `Set-Cookie`, `response-headers-not-projected` explains
that the cookie never reaches the operation's output (OA31-123) and says whether the
description declares a cookie API key that takes it as context.

The client resolves protocol references for parameters, request bodies, responses and
supplied Path Items using the source edition, and each schema's lexical context decides
its dialect, schema-level overrides of `jsonSchemaDialect` included. No schema of the
description is evaluated on the request side: a schema a pull leaves out never stops a
call, which writes each value by its own JSON type. Regression tests cover the 3.0 and
3.1 rules for GET and DELETE request bodies that [request media](#request-media) states.

### Reports

A 3.2 QUERY with no declared request body or only excluded representations is
omitted as `excluded` under OA32-012. Pull, preflight and invocation report
`query-request-body-excluded` and point to the operation's `requestBody`. Declare
a request body with a usable media type there. A saved binding for this target
is reported as `unassessed`.

A target no existing binding of the source accounts for is offered. When its key already
identifies an operation of the document, as a key or an alias, the pull compares the
offered input and output with that operation's: equal, it adds only the binding,
realizing the existing operation, with `reused: true`; different, it omits the target as
a `conflict` carrying the offered input and output; unable to compare, it omits it as
implementation-unsupported. An offered operation never claims the author's shape: when a
schema it needs is held in the document under the same key with another shape, it is
omitted as a `conflict` (`schema-conflict`) naming that entry. When the document already
has a binding under the target's binding key, the target is omitted as
implementation-unsupported with `openbindings.openapi.binding-key-occupied`; the key is
never changed to avoid it. Its message names that binding and the source it binds, which
may be the pulled source's own binding left unmatched after the source was replaced, and
`details.binding` labels it, `bindings/<key>`. Implementation-unsupported omissions carry the target's
operation pointer as `details.target` and, when it has one, its key as `item`. A Path
Item whose own `$ref` is malformed, such as one with a literal `{` in a file name, is
reported as `invalid` with `openbindings.openapi.path-item-reference-malformed`. The
message gives the reference, what is wrong with it and, where it can, the corrected
spelling. The pull stays non-exhaustive, since that path was not read. Each
webhook is reported as `excluded` under rule `OA31-025`. So is a target that needs
something else the kinds' exclusions table lists (OA31-132), under the rule that applies
it: before 3.2, a required request body declaring only `multipart/*` types other than
`multipart/form-data` under `OA31-073` (`request-media-excluded`), every security
alternative naming an http scheme other than basic or bearer under `OA31-098`
(`security-scheme-excluded`), and every effective server of another scheme than `http` or
`https`, when the host accepts no base URL of the caller's own in their place, under
`OA31-093` (`server-scheme-excluded`). The query and form `deepObject` style sends primitives as one pair and arrays under the binding's `arrayFormat`, but neither in 3.2, where pull leaves out a shape that admits no object. Pull offers eligible declared shapes with `array-format-chosen`. For a required styled header whose value cannot be sent, pull identifies the parameter and the unsendable member. For an omitted target the report identifies the deciding rule or the declaration to repair. Reasons include `parameter-list-unusable` (`OA31-029`, naming the
parameter by `name` and `in`), `trace-unsendable` for a TRACE target requiring content,
a credential, a cookie or a header parameter (`OA31-109`), `path-key-unusable`
(`OA31-091`), `path-dot-segment-unusable` (`OA31-027`),
`ambiguous-path-item-merge` (`OA31-028`), `parameter-name-unusable` (`OA31-067`),
`cookie-parameter-unusable` (`OA31-072`), `response-media-key-unusable` (`OA31-105`),
`request-media-unusable` (`OA31-035`), `request-body-dialect-unusable` (`OA31-079`),
`path-template-unmatched`
(`OA31-031`), naming the template expression no path parameter corresponds to or the path
parameter in no template expression, `parameter-declaration-unusable` (`OA31-023`),
naming by its JSON Pointer the effective parameter whose reference does not resolve in the
supplied documents, that lacks a string `name` or `in`, that is required and declares neither `schema`
nor `content`, that declares both, whose `content` has no key, multiple keys, or a media range
other than `*/*` and `text/*`, or that, as a path parameter, does not
declare `required: true`, `response-declaration-unusable` (OA31-023) for a scalar
response declaration, `request-charset-unsendable` (`OA31-074`) for a required body
every key of which is text in another charset than UTF-8 or US-ASCII, the form rules
naming the member or Encoding Object at fault, `form-content-type-unusable` (`OA31-078`),
and `form-part-unsendable` for a member the body
requires whose transfer coding declarations conflict (`OA31-084`, or `OA30-019` under the 3.0
kind), and `security-alternative-unusable` (`OA31-098`), naming each alternative's schemes and
the scheme, header or field at fault. Under the 3.0 kind a `mutualTLS` scheme is
malformed (`OA30-024`) and disables only the alternatives naming it. So is a scheme without
a valid `type`, an `apiKey` scheme without a valid `name` or `in`, and an `http` scheme without
a `scheme` (`OA31-023`); the message says which of them it lacks, and never what stands there
instead. A reference that cannot be resolved to a scheme is malformed as well, and so is a
`type` that the edition does not define. Only in 3.2 a later version
may still define it, and it is this implementation's limit (`security-unimplemented`). A usable target
with such a scheme in another alternative carries `security-alternative-unavailable`. A reason several rules decide names the rule that
applies and identifies the required parameter:
`header-parameter-unusable` under `OA31-108` for a
required field a header parameter cannot be sent as, or `OA31-071` for a required name
that is not a token; and `content-parameter-unusable` under `OA31-063` for a form media
type or `OA31-074` for a charset other than UTF-8 or US-ASCII. A malformed Response Object, its content map or a Media Type Object is
excluded under OA31-023 with `response-declaration-unusable` and its declaration pointer.
An effective `security` value of a type other than array is excluded under OA31-023
with `security-declaration-unusable` and the deciding declaration's pointer. The same code
reports, under `OA32-033`, a 3.2 target whose security names a scheme by a reference that needs
a base URI its document lacks, or that has more than one target. No call is then sent, whatever
other login the target has. Giving the document's `location` supplies the base. An
Authorization collision points to the Security Requirement Object combining the schemes.
Excluded targets do not keep a pull from being complete. An implementation-unsupported omission says what this
implementation could not represent: `operation-description-unavailable` identifies a declaration the implementation could not read, with its JSON Pointer
in `details.declaration`,
`form-body-unimplemented` the form member at fault and why, or the kind rule that keeps
one member from being sent when the body does not require it, and
`security-unimplemented` each alternative and what it needs.

When an offered input leaves out an unsendable optional parameter, the added binding's
`lossy` entry or the existing binding's notice reports `parameter-not-sendable`.
Its details give the parameter's location, declared name and rule.
A form-style cookie parameter sends an array when its expansion produces exactly one
cookie pair (OA31-072). In 3.2, cookie style also admits repeated cookie pairs
(OA32-015). Pull discloses shapes that can exceed the permitted expansion.

An OpenAPI 3.1 description embedded without `location` has a private base for its
Schema Objects (OA31-011). Pull can project a schema with a relative `$id` when a
reference reaches it by that identifier or by its JSON Pointer. An embedded schema whose `$id` equals the containing document's
address, including an empty identifier or `#`, prevents admission of the document.
Give that schema a distinct resource identifier. A relative OpenAPI
reference that needs a document base still requires `location` (OA31-020). Relative
server URLs still need a retrieval URI or a base URL supplied by the caller. The host
supplies external resources through `Options::resources` (OA31-016).

An omission names missing resources for the declarations its target depends on. These
include its parameters at both levels and their schemas, its request body and its media's
schemas, its Response Objects and the security schemes its requirements name.
A `referenced-resource-missing` disclosure names the files needed to project
a schema. A `request-body-not-sendable` disclosure names what the request body needs. Each
resource is named by its absolute URI, resolved against the base of the document or
schema holding the reference (OA31-019), with its fragment and without userinfo. The report gives the source pointer. Each loss or omission that names missing files also lists
their fragment-free URIs in `details.inventory.requiredResources`. A relative file with no
base uses its relative spelling. Existing bindings carry a `referenced-resource-missing`
notice with the same inventory on refresh and check. Missing resources are also listed
in the pull's inventory limitation. For a 3.1 reference into `definitions`, the report
identifies the unchecked schema. When a sibling `$id` changes a fragment reference's
base, the report gives the resolved URI. When an offered input lacks an external schema, the
warning names the resource to supply.
For an unmatched relative schema reference under the private base, the report gives
the authored reference and its pointer. A report is exhaustive when the
supplied resources establish every interaction and pull read every place under `paths`
where an operation could be; otherwise its limitation is
`openbindings.openapi.inventory-incomplete`, with the resources that would establish
more. The kinds ignore what OpenAPI does not define (OA31-023), so an entry pull cannot
read as a path or a method, such as `pets/{id}`, `GET` or a path written beside `paths`,
is no fault and refuses nothing. Its operation may still be what an existing binding names, so the limitation
names it, and an unmatched binding of that report is not known to be gone. Members that
start with `x-` are the exception. A description without `paths` counts only when the
source already has a binding. `paths: {}` says that there are no operations.

Pull first matches an existing binding of the source by its exact `path` and `method`.
If no operation is there, it checks for the same method at a path that differs only
in its template names (OA31-027). A stale proposal takes the new path and maps each
path parameter to the value that supplied its old position. Swapping two names keeps
the two values in order. The other slots of the member map keep their values.
A JSONata binding stays unassessed. If a member map cannot express the old inputs,
as when two distinct inputs now share one path parameter, pull reports
`binding-repair-unavailable`. Pull also reports this reason when the next exact
pull would treat the repaired map as generated and replace a name or slot it
was meant to preserve. That can happen when the author gave a query input a
location-qualified name or deliberately omitted an optional parameter.

For an author's member map on the same path and method, pull also follows a
parameter's name across locations. When one slot loses its parameter and exactly one
parameter with that name is declared elsewhere, pull proposes moving the slot. The
destination must be unoccupied and the resulting binding must be usable. The proposal
keeps the author's input member or constant and carries the usual change classification.
Ambiguous moves use the ordinary repair.

When both path checks miss, pull looks for an unbound target whose `operationId` as
written supplies its operation key. Its generated binding key, including the pull's
key prefix and source suffix, must equal the absent binding's key. Pull proposes the
target's generated binding data, keeps authored response adaptations, applicable media
choices and `x-` members, and judges the operation's input and output for changes.
An exact or template match held by any binding of this source takes precedence.

A binding still unmatched as `target-absent` can carry `details.renameCandidates`.
Each entry is a binding label, such as `bindings/inventoryCount.api`, for a newly
added operation whose input and output compare equal under the same rules as reuse.
Adding the candidate's operation key to the existing operation's aliases lets the
next pull reuse it. An operation with no input members and no output gives no rename
evidence. Pull omits the detail when there are no candidates. These comparisons share one
bound for the whole pull, a count of steps. Past it, pull names no candidate, and each
`target-absent` message says that it stopped looking.

Pull judges the matched binding side by side. The input side is pull's when its
member map is one pull writes: the `body` slot names `payload`, and each parameter slot its
parameter's own name, qualified by location or not, or a constant where
pull now writes a constant for that parameter, of any value, or where the target no longer
declares it. Any other constant may be an author's restriction of the request, such as one
fixing an optional `tenant`, so its member map is the author's and kept. When the binding names `media`, pull uses the most specific matching
request content key (OA31-033) and the representation the binding sends. Each binding
can select its own body schema for the same target. Pull keeps the authored spelling,
including parameters such as `charset=utf-8`, and proposes input changes under the
member named by that binding's `body` slot. The output side is pull's when the binding has no `output` or `failure`. A side an author
shaped is kept as written, and pull proposes for it only what the wire now requires.

A map that is pull's except for the member names of its path slots is what pull leaves after
a path parameter's rename. Pull keeps each of its slots while the target declares the
parameter, and also proposes each optional parameter and body it lacks, as it would for its
own map. A slot for a parameter the target no longer declares goes, as from every map, and
the proposed input loses its member. Pull adds no optional slot whose member name another slot
or the operation's input already has. The `parameters-not-mapped` notice names that parameter
or body, with a free member name for it. A path slot named as pull qualifies one, such as
`path_key` for `key`, counts as pull's own, so a refresh can rename it. A saved binding
says that an omission was deliberate only when the operation declares the member left out. A host
that wants to keep any other records that.

An author's member map is also judged through itself: the input it gives the target now is
the input pull would write for that binding, compared with the operation's input as a
pull-written input is. Each member a slot names takes the schema pull projects for that
slot, or `{"const": <value>}` where pull fills the slot with the one value the parameter's
schema admits; a member several slots name takes their schemas under `allOf`, and is
required when any of its slots is. A constant slot is the binding's own and gives no member,
and so does a slot for an optional parameter no value of which can be sent, which pull's
own projection leaves out. The input is a closed object of these members. With the rest
slot `"*"` the input is the body's schema, alone when it admits only objects, otherwise
under `allOf` with an object of the other members; beside other members, the body's schema
must provably admit them and declare none of them. So a map renaming a member, or fixing
an optional parameter with a constant, is `current` until the description changes what it
gives.

A member map may take a part of the input the operation declares (OA31-044), whoever wrote it.
Pull compares only the members the map takes, so the rest make no binding stale. A map that
leaves out a declared member pull's own map would take is the author's. The `input-members-not-taken` notice names the
declared members a map leaves alone and asks for nothing. An input that also admits undeclared
members, having no `additionalProperties: false`, is no reason for `stale` either.

A proposal made for another reason keeps all of that: the members left alone, the input's own
annotations and whether it admits undeclared members. So after an author renames a member in the
map, the old one stays beside the new until the author removes it. Pull cannot tell it from a
member with a purpose of its own.

This holds for an object schema of `type`, `properties`, `required`, `additionalProperties` and
annotations, given in place or by a plain reference. An input that can hold an object and says
more, as with `allOf`, `dependentRequired`, `minProperties` or `type: ["object", "null"]`, is
compared whole. If it then differs, pull cannot tell whether the difference concerns the map. The
input is `unassessed` with `input-map-not-assessed`, and pull proposes no other. Pull adds no
optional slot to the map beside such an input either.

An output member map is judged through itself the same way. It gives a closed object: its
body member holds the value pull projects the content as, and is required when every
documented success response declares content; each header member holds a string, the
field's `$headers` value, and is required when every documented success response declares
that field `required` and the response view holds it. With `"*"` the content's schema
stands beside the header members: alone when there are none and it admits only objects,
otherwise under `allOf` with an object of them, which needs every success response to
declare content and the content's schema to provably admit those members and declare none
of them. Pull projects the success response separately from responses selected
by `failure`. With that selection, an output differing from the success projection
remains unassessed.

For an OpenAPI 3.x binding still at its exact target, pull also checks selected
failure statuses that can deliver a body. It can prove a type conflict when the
response declares only `application/json` and both schemas directly specify
string, boolean, integer or number with at most supported annotations. A selected
404 allowing integers conflicts with an operation promising strings, even if
the 200 response still supplies strings.

Such a binding becomes `unassessed` with `failure-output-conflict` if it would
otherwise be current or carry `judgedPartsCurrent`. Any earlier uncertainty
about unjudged members remains in a notice. Other findings and proposals stand
with the conflict in a separate notice. When the check lacks sufficient evidence,
`failure-output-indeterminate` is a notice only. A current row alone does not
establish compatibility of all selected responses.

A keyword pull reads and cannot write, such as a `pattern`, stops no judgment: pull compares
and proposes what a fresh pull writes. A proposal that leaves one out is at least `dangerous`.
Every entry whose schema leaves one out carries the `schema-not-projected` notice, a `current`
one too. Where a changed schema of an output leaves one out, the source's own schema may still
fit where the written one does not. A `pattern` limits only strings, so pull doubts a break
only when the comparison finds it in a string's length or in an `enum`, `const` or `anyOf`.
That change is `dangerous`, also when the keyword stood elsewhere in the schema. Any other
break, as in a type or a required name, is `breaking`. The comparison gives its first finding,
so a doubtful one can stand before a break. A keyword left out of a schema that did not change
hides no break.

A side is judged around each member pull cannot judge: one whose projected schema, or a
schema it reaches, holds one pull cannot read, such as a reference that does not resolve or a
keyword whose value its dialect does not admit, and a body member pull has no schema for because it cannot project the selected
representation or send the optional body. Pull compares the side with each such member's
schema set to `{}` on both, where the operation's schema is an object holding no reference
or applicator that could also describe it. When only those members differ, the binding is
`unassessed`, its message naming each; when another part differs, the binding is `stale`,
and its proposal keeps the operation's own schema for each such member it declares, so
applying it never replaces an author's schema with less than the source says. A stale
entry's message names every part left unjudged, of either side.

If a binding selects a form media whose schema excludes objects, pull leaves the
mapped body member unjudged and compares the remaining input and the output.
Proposals for other differences preserve the held body slot and its input
member's schema and required status. The body finding names another usable
media when available. Otherwise it points to the optional input member that can
be omitted or to the required request body declaration that needs usable media.

For an unadapted response, pull can also judge around the whole output of a single
`200` success response with one `application/json` representation. When its schema
is an external `$ref` that pull cannot resolve, the operation's output must consist
of that same absolute `$ref` with the fragment intact. Pull compares against the URI
resolved using the description's base. The reference remains eligible after bundling
when the operation still carries it directly. If the binding data and input are current,
the report says `only-unjudged-members` and names the URI. Pull can see changes to the
reference or the response around it. The external file's contents are beyond what it
can see. A binding with this primary reason carries `judgedPartsCurrent: true`.
Every part pull judged is current. The entry stays unassessed and the report
incomplete. Other reasons give no such assurance.

When the source marks a bound operation deprecated, every pull reports a notice
on its existing binding entry. The notice gives the source method and path in
`details` on any status. It changes no status, proposal, or completeness.
The author decides whether to mark an existing operation or binding deprecated
(OpenBindings §5.1 and §5.3).

| Existing binding | Pull report |
| --- | --- |
| Member map, data and schemas as pull would write them now, `x-` members, the author's response adaptation and an author's `media` for pull's key aside | `current` |
| A side pull writes that differs | `stale`, proposing that side's binding data and schemas whole |
| An author's member map whose slots name a parameter the target no longer declares, or lack a newly required parameter or body, or that lacks a `media` the declarations now need | `stale`, proposing that change to the data and the input the repaired map gives where the operation's differs; a `media` goes with the request body |
| A binding whose `media` matches no key the target's request body declares, or several alike | `unassessed`, `media-unmatched`, with no proposal ([request media](#request-media)) |
| An author's member map that such a change would still leave unusable, as a call admits a binding | `unassessed`, `binding-repair-unavailable` |
| A member map giving the operation's input, or a part of it | `current`, with an `input-members-not-taken` notice when declared members are left |
| An author's member map giving another input for a member it takes, or taking one the operation does not declare | `stale`, proposing that input beside the operation's other members |
| A member map naming its members, where the operation's input differs and says more than an object schema's members | `unassessed`, `input-map-not-assessed`, with no proposal for the input |
| An author's member map with `"*"` beside members the body's schema may not admit, or gathering a body pull has no schema for | `unassessed`, `input-map-not-assessed`, saying which |
| Input passed as the native request | `unassessed`, `input-not-mapped` |
| An author's output member map giving the operation's output | `current` |
| An author's output member map giving another output | `stale`, proposing that output with its directional change class |
| An author's output member map with `"*"` where not every success response declares content, or beside header members the content's schema may not admit | `unassessed`, `output-adapted`, saying which |
| An authored `failure` map with an operation output pull cannot judge against the mapped responses | `unassessed`, `output-adapted`, with an `obiDocument` remedy identifying the binding to review |
| A side differing only in members pull cannot judge | `unassessed`, `only-unjudged-members`, `judgedPartsCurrent: true`, naming the members, or the unread file and its reference when that is what prevents judgment |
| A matching whole-output external reference with current binding data and input, as described above | `unassessed`, `only-unjudged-members`, `judgedPartsCurrent: true`, naming the absolute URI |
| A side differing in other parts too | `stale`, proposing the side with the operation's own schema for each such member; the message names them |
| Any stale binding | Its message names what differs: the binding data's members and member map slots, the members the operation's input or output gains, loses or changes, and the nested keyword pointers and required names that differ |
| A pull-written output that differs where the projection holds a schema pull could not read, or a side that differs where no member can be told apart | `unassessed`, `schema-contract-not-projected` |
| A side that would be unassessed for a schema contract that pull cannot project because a file was not supplied | `unassessed`, `referenced-resource-missing`, naming the reference and its pointer and giving a `resource` remedy |
| A side that differs, with unmatched references in unordered combinator branches and no evidence of correspondence | `unassessed`, `schema-reference-ambiguous`, naming up to five references per side and counting the rest |
| A target this implementation cannot represent | `unassessed`, with its reason |
| Data carrying a JSONata expression, which pull cannot judge since it does not say what it takes or gives | `unassessed`, `input-not-mapped` for an `input` expression and `output-adapted` for the others, with an `obiDocument` remedy identifying the binding to review |
| Data naming a target that is not valid under the kind, such as one with a member the kinds do not define or a string that is not a JSONata expression | `unassessed`, `binding-data-invalid` |
| A binding whose selected success media matches no applicable content key | `stale` with a repair proposal and a `response-media-unmatched` notice naming the selected media (OA31-105) |
| A binding with selected form media whose body schema excludes objects, or the array that parts without names need | `unassessed`, `form-body-non-object` or `form-body-non-array`, naming the incompatible types and the binding's `/media` |
| A binding whose target depends on an unread external Path Item | `unassessed`, `path-item-resource-missing`, with the resource remedy also reported by invocation |
| A binding whose target sits under a local Path Item reference that does not resolve, or whose Path Item or method is not an object | `unassessed`, `operation-description-unavailable`, naming the declaration to correct |
| A binding for which pull finds no matching target | `unmatched`, `target-absent` |
| Any other data | `unmatched`, `binding-data-unrecognized` |
| A target the source marks `deprecated: true` | `notices` includes `openbindings.openapi.deprecated-operation` on added and existing binding entries |
| A member map that does not take every input member the operation declares | `notices` includes one `openbindings.openapi.input-members-not-taken` notice with the names in `details.members` and no remedy |
| An authored member map that leaves out declared parameters | `notices` includes one `openbindings.openapi.parameters-not-mapped` notice listing the parameters by location and name. An optional one whose own member name is taken has a free name in `member`, and an optional body in `details.body.member` |
| A target whose success response declares `Set-Cookie` | `notices` includes `openbindings.openapi.response-cookie-not-projected`. If the output map already names `Set-Cookie`, `openbindings.openapi.output-header-unexposed` carries the context guidance. |

Pull uses the SDK's directional schema comparison to classify an established difference.
The existing operation is the target contract and the proposed realization is the candidate.
The proposed input must accept every input the old contract accepted. The existing output
must admit every output the proposal can produce. An incompatible verdict is `breaking`.
Other differences are `dangerous`, including a compatible change, a data-only repair and
a slot present on only one side. An indeterminate or failed directional comparison gives
`dangerous` because incompatibility has not been established. If the earlier identity
comparison cannot establish a difference, the existing row remains `unassessed`.
A proposal never carries the operation's `description`, the binding's
`preference` or `idempotent`, or the author's `x-` members, response adaptation and
`media` for pull's key, which it keeps. Each `schemas` entry the document already holds
under a key a report entry relies on is listed too. A `stale` named schema includes the
proposed schema and the JSON Pointers that differ. A named schema uses the directions of
the projected slots that reach it, including through another named schema. An incompatible
verdict in either applicable direction is `breaking` when it establishes a risk to a caller.
For example, in 3.1 and 3.2, adding only a required list to a plain named object can
make its only consuming input wider. If the object is used only under `not` or a
zero-match constraint (`minContains: 0` and `maxContains: 0`), fewer matching
objects can admit more inputs. Pull reports this case as `dangerous` when it can
establish that reversal through the input properties and references. A second use
that really restricts input keeps the proposal `breaking`. Identity comparisons follow the
comparison profile's identical mode with the source
puller's reference rule: a reference to a relocated key, spelled the same at the same
place on both sides, is a leaf, so a change behind it is reported once, at the schema's
own entry. Every other reference is followed. Pull assigns schema names for the whole
report before judging bindings and offering additions. An unchanged contract can keep
its held schema name even when the publisher trades names, reuses a name, or adds a
path that changes generated numbers. When corresponding references establish a name
the author chose, a proposal keeps that name and reports the schema change there.
Competing names or shapes leave the change `unassessed` (`schema-reference-ambiguous`).
When a schema reference change could change a contract that shares the operation slot and
pull cannot establish that the edit works for both, the binding is `unassessed`
(`operation-contract-shared`). Its message names what the source changed, and the binding that
shares the operation or the place in the document that refers to its schema.
Pull updates a held schema in place when every binding that reaches it still
uses its source counterpart. A binding whose endpoint the source no longer
declares has no counterpart and does not count. A reference may move within a contract and keep
using the same name. If a name changes hands, pull keeps the held schema for
its old readers and gives the replacement a free name. A binding whose schema
change is unassessed keeps its held contract. Applying a single entry can
leave a binding with only part of a publisher's update. The next check reports
a remaining contract difference as stale.

An addition or a proposal carrying an input or output relies on every key the
schemas it carries reach. A binding judged without
such a proposal, or one realizing an existing operation, relies only on the keys its
comparison kept as leaves, and a listed entry's comparison may rely on further keys in
turn. So a document holding the source's `Item` as `WarehouseItem`, beside an `Item` of
its own, has that `Item` neither listed nor judged stale. Identical mode compares
the structure of guarded cycles through `properties`, `additionalProperties` or
`items`, including when the document uses different definition names. An unguarded
cycle, a closing reference with a constraining sibling, or an `allOf` merge through
a cycle leaves the comparison unassessed. Annotations an author adds never make an
entry stale.

The supported profile uses GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS and anonymous bodyless TRACE, declared
HTTP(S) servers with variables and relative URLs or a caller's base URL, path, query,
header and cookie parameters, finite request bodies in JSON, text, Base64,
form-urlencoded and multipart form media, finite responses in any media, and supplied
references. Client certificates for mutualTLS, security acquisition, streaming delivery, webhook services and ambiguous Path Item merges remain outside the profile. An operation's callbacks do not affect its
request. A Paths key with a plain or percent-encoded dot segment or a backslash makes its
targets unusable. The client encodes literal Unicode and spaces and preserves encoded literals.
A TRACE request can send path and query parameters. Pull omits its optional header, cookie and body
slots. Selecting a credentialed alternative refuses the call. A malformed response key is disclosed
and skipped when forming `Accept`. The
[CRUD consumer](https://github.com/openbindings/openapi/blob/main/examples/openapi-json-path-consumer/src/crud.rs) exercises both
manually authored and pulled documents through binding and operation invocation,
including an authenticated PATCH.

`Options` owns immutable client/graph budgets and supplied resources. The adapter
caches one prepared source by kind and data and charges retained metadata, a server
list shared by several operations once. A cold invocation or preflight prepares just its target. A call to a different target
reuses the admitted document graph. A source check or pull prepares the full inventory,
which subsequent calls can reuse. The cache keeps its own copy of the source
data's exact text, never the document or request the data came in, so a check
request's context or the rest of a pulled document is not kept alive with it.
`result_bytes` also bounds a pull's encoded additions (`pull-result-limit`), separately
its whole encoded report (`pull-report-limit`), keys and separators included, whose
entries are charged as they are written so building stops early, separately the schemas
it copies into the inputs authored member maps give (`pull-result-limit`), charged as each
binding copies them, and every challenge. Existing bindings that realize one operation at
one target share one schema comparison and one classification of the change a proposal
makes, and so do bindings whose authored maps give the operation the same input. Alternating sources on one provider re-analyzes each source. A cache miss evicts the previous
entry, then analysis runs outside the cache lock before inserting its bounded result.
Concurrent misses may compute identical results more than once; the last completed
analysis replaces the single entry. A failed analysis retains no new entry.
Warm timings apply to repeated use of
the same source. A provider per source avoids alternating-source cache misses, and
providers made with `share` use one analysis whatever transport each is bound to. No cache lock is held across host I/O.
Source, result, input and body limits are finite. Logical budgets are not RSS
measurements. Host policy belongs to the application; the qualified reqwest companion
follows no redirects itself (the adapter follows them through it, one call per hop) and
performs no implicit retry or credential acquisition.

## Verification

Run `cargo test --locked --offline` for the full adapter suite, including native HTTP and
the candidate's conformance corpus (`--test conformance`, which prints its counts). After
copying a newer corpus, `CONFORMANCE_BLESS=1` rewrites `COVERAGE.txt` for review, keeping
the notes on unchanged lines.
The consumer verification entry point is `python3 tools/verify-openapi-json-path.py --wasm`
from the repository root. Archive qualification additionally requires
`--archives --sdk-source <cached-sdk-checkout>` at the pinned revision.

The maintained [external consumer](https://github.com/openbindings/openapi/tree/main/examples/openapi-json-path-consumer) shows
pull, save/reload, explicit evaluator setup, received responses and followed redirects,
and a finite call helper that preserves the actual terminal even if `send` reports
closed admission, and ends the call unsent when `send` refuses a value it does not
accept. Its thin TypeScript probe passes JSON as text through Wasm. It is
qualification code, not a published first-class TypeScript adapter API.

The Wasm probes run in Node, not in a browser or a Worker runtime. Native HTTP and the
Node/Wasm seam qualification do not establish browser network support, package
publication, or full OpenAPI coverage. Worker evidence comes from the
[workerd harness](https://github.com/openbindings/openapi/tree/main/examples/openapi-workerd-harness), run by
`python3 tools/verify-openapi-workerd.py`, which CI does not run.
