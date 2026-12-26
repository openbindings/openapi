# openbindings-openapi-exposure

Puts operations of an OBI at HTTP addresses. An author states once where each operation
stands. From that, this optional crate gives

- **a description:** an OBI for callers, with an OpenAPI 3.1 document and one binding for each
  operation, of the kind `openbindings_openapi::KIND_31`, and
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

A host that already has a binding and its description states by hand, as places, what they say.
It uses the reading alone, never calls `describe`, and keeps publishing what it has. Keeping
the two equal is then the host's task, down to the refusals 400, 404 and 415: nothing here
compares them. A path's field gets the member's name in the place, whatever the existing
description calls it, because that name is not sent.

## Shapes

| | |
| --- | --- |
| Address | `POST /<key>` with the input as the JSON body, or a method (GET, PUT, POST, DELETE, PATCH) and a path. Each part of a path is fixed text or one `{member}`, and the name in braces is always the member's own |
| Path, query, header | A string, number, integer or boolean. In the query also a list of one of them, as a repeated name |
| Body | JSON: the whole input, one member (`Place::body`), or every member without another place. With POST, PUT or PATCH and no member placed elsewhere, the whole input is the body at any path: `Place::at("POST", "/orders")`. A call without input then has no body, and `{}` has the body `{}` |
| Success | One JSON value, no value, or several as JSON Lines or server-sent events. The author chooses each status. An operation that states no output can give a value or none and so has both statuses, and one whose output is `false` has only that of `Place::empty` |
| Failure | Refusals here are 400, 404 and 415. 400 is a request that does not say an input of the operation, also one with a query parameter that the description does not have. 404 is an address that `Place::except` leaves out, and 415 a body that is not marked as JSON. The host states its own for each operation. `outcome` is a value that comes with a failure status, such as a "not found" that the operation's output declares. No failure can have that status here, though a range such as `4XX` or `default` may stand beside it. What `failure` sends is not compared with the Response Object that `fails` states |
| Sign-in | The host's own Security Scheme Object. A key stands in a header. State the answer 401 for each operation with `fails`: `notes` of the description names each one without it |

`Unfit` gives every other shape a reason and says whose limit it is: OpenAPI's, the kind's, this
package's, or a mapping that does not fit. OpenAPI 3.0, 3.2 and Swagger 2.0 are called by the
adapter and not written or served here.

**What cannot be said with this crate,** though OpenAPI or the kind may allow it:

- input in cookies or in the whole query string, objects in the path, query or header, lists
  outside the query and the body, and lists in any form but a repeated name
- a part of a path that mixes text and a field, such as `{id}.json`
- a member in two places, or a constant that the caller does not see
- a place for a member that the input's schema names only under `allOf`, `anyOf` and the like
- a member as one of the header fields that the request states itself or that belong to the connection or
  a proxy, such as `Content-Length` and `Host`, or as `Content-Encoding`
- forms, multipart, files, and text or binary as a body or a result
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
members have places of their own, what the input says of all of them together is left out, such as
`oneOf` or `minProperties`. The remaining body keeps `additionalProperties` and `propertyNames`.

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
