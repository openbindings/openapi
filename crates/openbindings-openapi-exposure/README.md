# openbindings-openapi-exposure

Puts operations of an OBI at HTTP addresses. An author states once where each operation
stands. From that, this optional crate gives

- **a description:** an OBI for callers, with an OpenAPI 3.2 or 3.1 document and one binding
  for each address, and
- **the reading of requests:** which operation a request is for, the input it says, and
  answers that agree with the description.

Each works without the other. The OpenAPI adapter does not depend on this crate.

```rust
use openbindings_openapi_exposure::{Address, Exposures, Found, Loss, Place};

let exposures = Exposures::new(&document, [
    ("getOrder", Place::at("GET", "/orders/{id}").fails("503", busy)),
    ("searchOrders", Place::at("GET", "/orders").accept(Loss::NoInput)),
    ("placeOrder", Place::at("POST", "/orders").header("Request-Key", "key").success(201)),
    ("watchOrder", Place::at("GET", "/orders/{id}/changes").events()),
    ("closeShop", Place::usual("closeShop")),
], &[])?;

let described = exposures.describe(&Address { server: "https://shop.example/v1".into(), ..Address::default() })?;

if let Found::One(operation) = exposures.find(&parts.method, path_after_the_mount) {
    let input = operation.decode(&parts, path_after_the_mount, &body, limits)?;
    // The host authorizes the input and calls the operation, then:
    let response = operation.answer(value.as_ref())?;
}
```

## Choosing the edition

`describe` writes a new OpenAPI 3.2.1 description with source kind
`openbindings_openapi::KIND_32`. To keep generating OpenAPI 3.1.1 with
`openbindings_openapi::KIND_31`, use `exposures.describe_for(&address, Edition::V31)`.
`Edition::V32` selects 3.2 explicitly. These calls describe the public mapping.
The supplier's existing descriptions stay unchanged.

For JSON Lines, a 3.2 `itemSchema` describes one record, even when that record is
an array. For server-sent events it describes an object whose `data` is a string
containing JSON. Its `contentSchema` describes that JSON and does not by itself
require a reader to validate it. In 3.1 the operation's output schema stays in
the OBI and `notes` records the omission from OpenAPI. The 3.1 binding uses
`responseRecords` to read successive values. The 3.2 kind already reads them
that way. Both bindings use `$json(data)` for events.

## Whole text and byte values

A new public mapping uses JSON by default. Choose each direction independently.
For example, to receive and return one UTF-8 string, use

```rust
use openbindings_openapi_exposure::{Place, Representation};

let echo = Place::at("POST", "/echo")
    .request_as(Representation::Text)
    .respond_as(Representation::Text);
```

`Text` uses `text/plain; charset=utf-8` and an inline string schema. Here the
charset must be explicit. Encode the request string directly as UTF-8, keeping
every leading U+FEFF. For a text response, the writer adds a UTF-8 signature
only when the value starts with U+FEFF. Remove exactly one signature if present
before checking the response string against its schema.

For example, the one-character string U+FEFF takes three bytes in the request
(`EF BB BF`) and six in the response (`EF BB BF EF BB BF`). A decoder that
keeps both marks returns two characters. In Node.js 22.19.0, `Response.text()`
removed both and returned an empty string. Once the status and content type
identify a text value, decode its bytes once with
`new TextDecoder("utf-8", {fatal: true}).decode(await response.arrayBuffer())`.
Do not strip another mark from the resulting string.

`Binary` uses `application/octet-stream`. State the operation value as
`{"type":"string","contentEncoding":"base64"}`. A value of `"AP8="` corresponds
to the bytes 00 FF. The raw media entry omits the string schema because Base64
describes the operation value. Extra schema constraints on the encoded text
need a separate mapping. The writer refuses noncanonical Base64.

These choices cover one whole input or one ordinary success value. A typed
empty body denotes the empty string. Omit the body and its Content-Type for
a call without input. A success without a value still uses the empty status.
The host checks the operation's schema, limits the received body and chooses
access policy. A mapping declares one representation per direction.

## What stays with the host

The crate never calls an operation. It opens no socket, checks no sign-in, sets no time or
size limit, and knows no router, tenant or runtime. The host

1. finds the caller and the tenant before it reads the body, and limits the body's size
2. authorizes the decoded input, which is **not** checked against the operation's schema
3. calls the operation, and keeps apart a call that gave no value from one that was stopped
4. cuts the connection when an answer fails after its first value. An answer that ends in
   the ordinary way counts as whole
5. answers through `answer`, `start`, `item`, `outcome`, `failure` and `refuse`, or with one of the
   statuses that `declares` knows. An answer that is not described is an error here, not a
   surprise for the caller. An unknown address (404) and a wrong method (405 with `Allow`) belong to no
   operation and are not described
6. **makes sure that an address never becomes its own implementation.** Only the host knows
   which binding it calls. It needs two things for that: every origin and mount point under
   which it can be reached, and the address that the chosen binding calls. If these meet, it
   does not make the call. A mark in the request that ends a second round is a second guard
   where names or proxies hide the first
7. compares the next set of addresses with every earlier one through `reassigned`, before
   it advertises the next set, and has a rule for each address that is named. It keeps
   `Exposures::targets` of everything it ever advertised
8. checks several sets under one origin, and its own pages, with `clashes`

With `Address::own_reading` the application keeps its own routes and uses the description
only. Then it states each refusal of its own with `Place::fails`, and refuses what
`Place::except` names.

## Reading an existing binding

When the OBI already describes the public address, select its binding by key.
For example, if the binding is named `picked`, use

```rust
use openbindings_openapi_exposure::Mounts;

let routes = Mounts::new(&document, ["picked"])?;
if let Some(target) = routes.find(&parts.method, path_after_the_mount) {
    let input = target.decode(&parts, path_after_the_mount, &body, limits)?;
    // The host validates and authorizes the call, then invokes its implementation.
    let response = target.answer(value.as_ref())?;
}
```

Pass the original path suffix after the host's mount point, keeping escapes intact.
The host chooses the mount and the implementation, handles failures and checks for
loops. The selected binding describes the public side. `target.operation()` gives
its operation key. `target.binding()` gives the original binding key.

This reader uses the existing inline OpenAPI 3.1 or 3.2 source. It never rewrites
the description or asks for the same mapping a second time. It checks for a
supported inverse, including the declared success statuses. For whole text and
raw bytes it reads the single media entry in each direction and checks the
operation schema and any explicit media choice. An ambiguous mapping or a
choice between several representations needs a different reader.

A query array declared with `style: pipeDelimited` and omitted or false
`explode` arrives in one pair. For example, `color=blue%7Cblack` supplies
`["blue","black"]`. The reader decodes the query once, so `color=%257C`
supplies `["%7C"]`. The separator cannot also stand for a pipe in an item.
Check the bytes your client sends. Swagger Client 3.38.0 can send
`color=blue%7Cblack` for the single item `"blue|black"`. The receiver must
read two items. For new addresses that need literal pipes, use repeated
names (`style: form`, `explode: true`).

Send a body without `Content-Encoding`. For an unsupported content coding the default
415 response includes `Accept-Encoding: identity`. A 415 for the media type alone
omits this header. A host that decodes the representation before calling `decode`
must supply headers matching the decoded bytes.

## Shapes

| | |
| --- | --- |
| Address | `POST /<key>` with the input as the JSON body, or a method (GET, PUT, POST, DELETE, PATCH) and a path. Each part of a path is fixed text or one `{member}`, and the name in braces is always the member's own |
| Path, query, header | A string, number, integer or boolean. In the query also a list of one of them, as a repeated name or, for an existing binding, a pipe-delimited array as above |
| Body | Whole text or binary as above. With JSON, the whole input, one member (`Place::body`), or every member without another place. With POST, PUT or PATCH and no member placed elsewhere, the whole input is the body at any path: `Place::at("POST", "/orders")`. A call without input then has no body, and `{}` has the body `{}` |
| Success | One text, binary or JSON value, no value, or several as JSON Lines or server-sent events. The author chooses each status. An operation that states no output can give a value or none and so has both statuses, and one whose output is `false` has only that of `Place::empty` |
| Failure | Refusals here are 400, 404 and 415. 400 is a request that does not say an input of the operation, also one with a query parameter that the description does not have. 404 is an address that `Place::except` leaves out, and 415 a body with an unsupported media type or content coding. The host states its own for each operation. `outcome` is a value that comes with a failure status, such as a "not found" that the operation's output declares. No failure can have that status here, though a range such as `4XX` or `default` may stand beside it. What `failure` sends is not compared with the Response Object that `fails` states |
| Sign-in | The host's own Security Scheme Object. A key stands in a header. State the answer 401 for each operation with `fails`: `notes` of the description names each one without it |

`Unfit` gives every other shape a reason and says whose limit it is: OpenAPI's, the kind's, this
package's, or a mapping that does not fit. OpenAPI 3.0 and Swagger 2.0 are called by the
adapter and not written or served here.

**What cannot be said with this crate,** though OpenAPI or the kind may allow it:

- input in cookies or in the whole query string, objects in the path, query or header, lists
  outside the query and the body, and other query array styles
- a part of a path that mixes text and a field, such as `{id}.json`
- a member in two places, or a constant that the caller does not see
- a place for a member that the input's schema names only under `allOf`, `anyOf` and the like
- a member as one of the header fields that the request states itself or that belong to the connection or
  a proxy, such as `Content-Length` and `Host`, or as `Content-Encoding`
- forms, multipart, file metadata, multiple representations and negotiation
- HEAD, OPTIONS and TRACE. An answer to HEAD has no content and so carries no result. A host can answer
  it as its GET, without the content. The other two call no operation
- several values as `json-seq` or in an answer that is not a success, and details of a failure
  after the first value
- several inputs for one call, callbacks, webhooks and WebSocket
- that an operation always gives a value: a success without one is always described

**Schemas come from the one document.** A schema that lies outside it is not fetched, and there
is no way to pass it in: bring it into the document's `schemas` first. An absolute reference stays in the
OBI for callers as it is, the OpenAPI document leaves that schema out, and `notes` says so. A
member can stand in the path, query or header only if its type can be read in the document.

**What the OpenAPI document cannot repeat of a schema** stands in the OBI, and `notes` names it. A
schema is left out if it, or one that it uses, has an `$id` or a name that no component can have
(OpenAPI allows letters, digits, `.`, `_` and `-`). If
members have places of their own, a condition such as `oneOf` can still apply to the whole input.
The remaining body keeps `additionalProperties` and `propertyNames`. For a split object with
`minProperties`, the minimum on the body is reduced by the number of members placed elsewhere.
For example, if two properties are required by count and the path carries one, the body must
supply at least one. When a parameter is optional, the body may need more if it is absent.
The OBI retains the full constraint and `notes` reports that difference.

## What is refused, accepted and named

- **A value would arrive as another value.** Refused, unless the author accepts the `Loss`: a call
  without input that arrives as `{}`, an empty list or a `null` that arrives as left out,
  or members without a place. An accepted loss stands in `notes`. For a list in the query:
  if the input requires it, callers cannot send it empty, so it is not refused and only named. If it is optional
  and may be empty, it needs `Loss::Blank`, and so does every list whose items may be `null`.
- **Callers cannot send a value.** The kind refuses it before anything is sent, such as an empty text
  in a path. It is named in `notes`.
- **A request has a query parameter that is not described.** It gets 400 and the operation is not
  called. Ignored, a misspelled `limit` would give the caller another answer than the one asked for, and nobody
  would notice. A header field that is not described is ignored, because browsers and proxies add their own.
- **A request fits two operations.** Refused. `/orders/{id}` and `/{id}/events` both fit
  `/orders/events`. With `except` on both sides that request reaches neither and gets 404. A fixed
  path beside a template of the same description is allowed, because OpenAPI matches it first
  and callers do not send that value. A host with a router of its own does the same.

An operation can have several addresses in one set, each with a binding of its own. Callers are told to
prefer them in the order given (`preference` 0, -1 and so on), so the first is the usual one. A
caller may still ask which one to use, as `ob` does. A set gives one
OpenAPI document. Several registrations have one each, and joining them is not offered. An
address is described with one form of answer. A host that also answers in another form, by
the request's `Accept`, does so beyond the description.

No method, safety or effect is read from a name. A caller may send GET, PUT and DELETE again
after a lost answer, so the method is a promise of the author.

A description holds no source, binding, extension or unused schema of the original OBI. It does
publish the texts, schemas and examples of the exposed operations, and everything in `Address`, as they are.
