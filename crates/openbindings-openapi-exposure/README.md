# OpenBindings OpenAPI exposure

Use `openbindings-openapi-exposure` to serve the operations of an OpenBindings
interface document (OBI) over HTTP. Define where each operation is available
once and use the same mapping for two tasks.

- **Describe the API.** Produce a caller’s OBI with an OpenAPI 3.2 or 3.1
  description and one binding for each address.
- **Handle a request.** Identify its operation and input, then prepare a
  response consistent with the description.

Each works without the other. The OpenAPI adapter does not depend on this crate.

A complete start. The host's own HTTP server calls `serve` with each request:

```rust
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use openbindings::{Document, JsonLimits, JsonValue};
use openbindings_openapi_exposure::{Address, Exposures, Found, Place, Unfit};

const OBI: &str = r#"{
  "openbindings": "0.2.0",
  "operations": {
    "getOrder": {
      "input": {
        "type": "object", "required": ["id"], "additionalProperties": false,
        "properties": {"id": {"type": "string", "minLength": 1}}
      },
      "output": {"type": "object"}
    },
    "placeOrder": {
      "input": {"type": "object", "required": ["lines"], "properties": {"lines": {"type": "array"}}},
      "output": {"type": "object"}
    }
  }
}"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let read = Document::parse(OBI)?.validate()?;
    let document = read.conformant().ok_or("the OBI is not conformant")?;
    // Every reason comes at once.
    let all = |why: Vec<Unfit>| why.iter().map(Unfit::to_string).collect::<Vec<_>>().join("\n");
    // `broken` below sends it, so callers are told of it.
    let failed = serde_json::json!({"description": "The host could not answer"});
    let exposures = Exposures::new(&document, [
        ("getOrder", Place::at("GET", "/orders/{id}").fails("500", failed.clone())),
        ("placeOrder", Place::at("POST", "/orders").success(201).fails("500", failed)),
    ], &[]).map_err(all)?;

    let address = Address { server: "https://shop.example/v1".into(), ..Address::default() };
    let described = exposures.describe(&address).map_err(all)?;
    // Read these once: what callers cannot send, and what the description leaves out.
    for note in &described.notes {
        println!("{note}");
    }
    // Publish `described.document`. It is the OBI for callers, with the OpenAPI document in it.

    let answer = serve(&exposures, Request::get("/v1/orders/7").body(vec![])?);
    assert_eq!(answer.status(), StatusCode::OK);
    let answer = serve(&exposures, Request::put("/v1/orders/7").body(vec![])?);
    assert_eq!(answer.headers()[header::ALLOW], "GET");
    Ok(())
}

fn serve(exposures: &Exposures, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    // A real host finds the caller and the tenant here, before it reads the body.
    let (parts, body) = request.into_parts();
    let empty = |status| {
        let mut answer = Response::new(vec![]);
        *answer.status_mut() = status;
        answer
    };
    // What follows the mount point, as it was sent.
    let Some(path) = parts.uri.path().strip_prefix("/v1") else {
        return empty(StatusCode::NOT_FOUND);
    };
    let operation = match exposures.find(&parts.method, path) {
        Found::One(operation) => operation,
        Found::Method(methods) => {
            let mut answer = empty(StatusCode::METHOD_NOT_ALLOWED);
            let methods: Vec<_> = methods.iter().map(Method::as_str).collect();
            if let Ok(methods) = HeaderValue::from_str(&methods.join(", ")) {
                answer.headers_mut().insert(header::ALLOW, methods);
            }
            return answer;
        }
        Found::Nothing => return empty(StatusCode::NOT_FOUND),
    };
    // Never an answer that the description contradicts. `notes` names each such case beforehand.
    let broken = |_| empty(StatusCode::INTERNAL_SERVER_ERROR);
    // Which representation the request takes is known before anything is called.
    let reply = match operation.choose(&parts) {
        Ok(reply) => reply,
        Err(why) => return operation.refuse(&why).unwrap_or_else(broken),
    };
    let input = match operation.decode(&parts, path, &body, JsonLimits::default()) {
        Ok(input) => input,
        Err(why) => return operation.refuse(&why).unwrap_or_else(broken),
    };
    // A real host checks the input against the operation's schema and authorizes it here.
    let value = call(operation.operation(), input);
    reply.answer(value.as_ref()).unwrap_or_else(broken)
}

/// The host's own implementation.
fn call(_operation: &str, input: Option<JsonValue>) -> Option<JsonValue> {
    input
}
```

A place can say more, such as a member in a header field, a failure or an answer with several values:

```rust,ignore
let exposures = Exposures::new(&document, [
    ("getOrder", Place::at("GET", "/orders/{id}").fails("503", busy)),
    ("searchOrders", Place::at("GET", "/orders").accept(Loss::NoInput)),
    ("placeOrder", Place::at("POST", "/orders").header("Request-Key", "key").success(201)),
    ("watchOrder", Place::at("GET", "/orders/{id}/changes").events()),
    ("closeShop", Place::usual("closeShop")),
], &[])?;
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

```rust,ignore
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
access policy. A request has one representation. An answer can have several.

## Several representations of an answer

`also_respond_as` adds one. `Exposed::choose` then finds the one for a request from its `Accept`:
the closest range decides, the highest weight wins, `q=0` refuses, and among equals the one that
the author stated first is given (RFC 9110 section 12.5.1). Ask it before anything is called. A
request that takes none of them is refused with 406, which the description declares. The
`Reply` writes the answer, with `Vary: Accept`. `Exposed::answer` and `start` are errors at such an
address, since they cannot know the request. The binding selects the first representation.

An address with one representation gives that one whatever `Accept` says, which RFC 9110 allows.

```rust,ignore
let export = Place::at("GET", "/orders/export")
    .lines()                                 // every value, as application/jsonl
    .also_respond_as(Representation::Json)   // exactly one value, as application/json
    .accept(Loss::LateFailure)
    .fails("500", failed);
```

One value beside several is a trap for some callers, so it needs `Loss::LateFailure`: whoever asks
for `application/json` gets a failure **after** the operation has run if it gives no value or more
than one. Programs that have only the OpenAPI document often take `application/json` first. The
document says it in the answer's description. The host collects the values of such a call, gives
`Reply::answer` the one that came, and otherwise answers with a failure that it declared.

## Members of the output in the header

```rust,ignore
let order = Place::at("GET", "/orders/{id}").response_header("ETag", "etag");
```

The member `etag` then stands in that field of a success and not in its content. Callers of the
OBI get it back as a member. The output has to be an object, and the member a string, as callers
read a header field as one. An optional member is an optional header. A text that no field can hold,
such as one with a line end, a space at an end or a character after U+00FF, is an error of `answer`.
There is no success without a value then, as callers would read `{}`. Fields that belong to the
connection, `Set-Cookie` and `Content-Type` are refused.

## Logins

State the logins of a whole set once, before it is described or read:

```rust,ignore
let all = all.logins(Logins::one("caller", json!({"type": "http", "scheme": "bearer"})))?;
```

Where operations differ, state every OpenAPI Security Scheme Object in `schemes` and what a
caller needs in `security`, and give an operation its own requirements with `Place::security`,
or none with `Place::public`:

```rust,ignore
let place = Place::at("PUT", "/orders/{id}").security([json!({"login": ["orders:write"]})]);
let logins = Logins {
    schemes: [("login".to_owned(), oauth2)].into(),
    security: vec![json!({"login": ["orders:read"]})],
};
```

Requirements are written as in OpenAPI: a caller needs one of the list, with every scheme and
scope that it names, and `{}` is a call without a login. Everything here is published, so it
holds no secret, and nothing of it is checked: the host does that. A field that only
OpenAPI 3.2 has is refused in a 3.1 description.

An API key can stand in a header, a cookie or the query. One in the query is no member of the
input, so `decode` leaves it out and `Exposed::query_keys` gives it to the host, by the name of its
scheme. The host takes a key only if it is given once, and calls nothing before `decode` has read
the request. That holds for the operations that name the scheme. Elsewhere it is an unknown parameter and refused.
A key with the name of a member at the same place is refused before anything is offered, and so
is one beside a member that is the whole query. A scheme that stands outside the description, by
an absolute reference or as a URI, could be such a key. So it is refused for an operation with a
member in the query, the header or a cookie, and otherwise named in the description's `notes`. A request that has one key twice, in the query,
in the header or in its cookies, is refused with 400.

An object in the query or in a cookie can give each of its members a pair of its own. If its
schema names the key, or gives a type to every other member, a request would not say which it is,
so the logins are refused. If its schema says nothing of such a member, a pair of that name is
the key, and never a part of the input. `notes` says so, and the described parameter excludes
that one name.

## What stays with the host

The crate never calls an operation. It opens no socket, checks no sign-in, sets no time or
size limit, and knows no router, tenant or runtime. The host

1. finds the caller and the tenant before it reads the body, and limits the body's size. Limits for
   the request line, the header and the time are its own too. The limits that it passes to `decode`
   hold for the body as it was sent, and in the same way for each value outside it. The input itself
   can be a level or two deeper and some bytes longer, by the members that hold these. A host that
   reads the input again as text must allow for that
2. authorizes the decoded input, which is **not** checked against the operation's schema
3. calls the operation, and keeps apart a call that gave no value from one that was stopped
4. cuts the connection when an answer fails after its first value. An answer that ends in
   the ordinary way counts as whole, and one without values is `start` and such an end
5. asks `choose` before it calls anything, and answers through `Reply::answer`, `start` and `item`,
   and through `outcome`, `failure` and `refuse`, or with one of the statuses that `declares` knows.
   `failure` takes the host's whole answer and compares its status, its media type and the required
   header fields with what `Place::fails` states. The host answers for what the content says. Some
   results cannot be answered after the call, so state a 500 as well. An answer that is not described is an error here, not a
   surprise for the caller. So is a value that callers could not read back as it was: an object with
   one member name twice, or a text with half a surrogate pair. An unknown address (404) and a wrong
   method (405 with `Allow`) belong to no operation and are not described. `Found::Method` has the methods for `Allow`. `item` is an
   error at an address that answers with one value at most
6. **makes sure that an address never becomes its own implementation.** Only the host knows
   which binding it calls. It needs two things for that: every origin and mount point under
   which it can be reached, and the address that the chosen binding calls. If these meet, it
   does not make the call. A mark in the request that ends a second round is a second guard
   where names or proxies hide the first
7. compares the next set of addresses with every earlier one through `reassigned`, before
   it advertises the next set, and has a rule for each address that is named. It keeps
   `Exposures::targets` of everything it ever advertised
8. checks several sets under one origin, and its own pages, with `clashes`. That takes new
   addresses and existing bindings, together as `Set`, and `Mounts::targets` gives the
   addresses of existing ones for `reassigned`

With `Address::own_reading` the application keeps its own routes and uses the description
only. Then it states each refusal of its own with `Place::fails`, and refuses what
`Place::except` names.

## Members outside the body

A member in the path, the query, a header field or a cookie is written as OpenAPI has it where a
parameter states no style. `Style` states another way:

```rust,ignore
use openbindings_openapi_exposure::{Place, Style};

let search = Place::at("GET", "/products/{ids}")
    .path_as("ids", Style::simple())                    // /products/7,8
    .query_as("filter", "filter", Style::deep_object()) // ?filter[color]=red
    .query_as("sizes", "sizes", Style::form().exploded(false)) // &sizes=S,M
    .query_as("area", "area", Style::json())            // &area={"x":1}, percent-encoded
    .cookie("session", "session");
```

| Style | Path | Query | Header | Cookie |
| --- | --- | --- | --- | --- |
| `simple` | yes, usual | | yes, usual | |
| `label`, `matrix` | yes | | | |
| `form` | | yes, usual | | yes, usual. One value, or a list of one item |
| `space_delimited`, `pipe_delimited` | | a list or an object | | |
| `deep_object` | | an object | | |
| `cookie` | | | | OpenAPI 3.2 only |
| `json`, `text` (a `content`) | yes | yes | yes | yes |

- A list has items of one plain type, and an object has a plain type for each member that its
  schema names: a string, a number, an integer or a boolean. `Style::json` takes any value.
- A list outside the query and any object need a style that the author states.
- `exploded(bool)` states `explode`, and `reserved()` states `allowReserved`. OpenAPI 3.1 has
  `allowReserved` in the query only.
- `querystring(member, representation)` makes one member the whole query, as JSON or text. OpenAPI 3.2
  only.
- `notes` names what a style cannot carry, such as a comma or `=` inside a piece of a header field, or
  a `|` under `pipe_delimited`. The caller's adapter refuses it before it sends anything.
- `describe_for` refuses an address that the chosen edition cannot say, and names the member.

An exploded `form` object and the `cookie` style give each member of an object a pair under its own
name. So `Exposures::new` refuses two members that one name could belong to. The usual way out is
`additionalProperties: false` in the object's schema, or another style. An object whose schema is open
can stand alone in the query. A member that the schema does not name gets 400, unless
`additionalProperties` gives the others a plain type.

A request is read by the same rules whoever wrote it:

- The raw text is split at the delimiter, and each piece is percent-decoded once after that. `a,b%2Cc`
  is the list `a` and `b,c`.
- In the query a `+` is a space, also under `allowReserved`, and `%2B` is a plus. In the path, in a
  cookie and in `querystring` a `+` is a plus.
- What is no percent-encoded UTF-8 gets 400, and so do a name that is there twice where one value
  belongs, a member that is there twice, and a member of `k,v,k` without its value. In the query `size=`
  and `size` are an empty text. In a cookie only `size=` is, and one without `=` is ignored.
- JSON in a body or a parameter gets 400 where a text or a member's name in it has half of a surrogate
  pair, such as `"\ud83d"`. No text can hold that, so a host could neither read nor answer it.
- Under `pipe_delimited` the delimiter is `%7C` or a `|` that is not percent-encoded. A value with both
  gets 400, since nothing says which of the two is data.
- Several lines of a header field that holds a list or an object in the style `simple` are one, joined
  with commas (RFC 9110 section 5.3). JSON has to stand in one line. Spaces and tabs around a comma are
  left out in a list of numbers or booleans only. In a list of texts they belong to the item, as callers
  send them so.
- A header field is never percent-decoded, and neither is a cookie in the style `cookie` or as `content`.
- Several `Cookie` lines are one field, joined with `; ` (RFC 9113 section 8.2.3). Cookies that are not
  described are ignored, since a browser sends every cookie of the site.

A part of the path can mix fixed text with fields, such as `/files/{id}.json` or
`/tiles/{x},{y}`. Text between two fields must hold a character that the first one cannot hold,
which `Exposures::new` checks by its type and style. An escape counts as the character that it stands
for, so `{x}%2E{y}` is refused like `{x}.{y}` where `x` can have a point. Two addresses such as `/files/{id}` and `/files/{id}.json`
are refused, as some requests fit both. A query in the path, such as `/files?view=all`, belongs to the
address: every request has it, and one without it gets 400.

## Reading an existing binding

When the OBI already describes the public address, select its binding by key.
For example, if the binding is named `picked`, use

```rust,ignore
use openbindings_openapi_exposure::Mounts;

let routes = Mounts::new(&document, ["picked"])?;
// A 405 has the methods of the mounted bindings at this path. `one` is for a host that looks at
// other routes next.
if let Some(target) = routes.find(&parts.method, path_after_the_mount).one() {
    let input = target.decode(&parts, path_after_the_mount, &body, limits)?;
    let reply = target.choose(&parts)?;
    // The host validates and authorizes the call, then invokes its implementation.
    let response = reply.answer(value.as_ref())?;
}
```

Pass the original path suffix after the host's mount point, keeping escapes intact.
The host chooses the mount and the implementation, handles failures and checks for
loops. The selected binding describes the public side. `target.operation()` gives
its operation key. `target.binding()` gives the original binding key.

This reader uses the OpenAPI 3.1 or 3.2 document inside the source, as JSON or as JSON or
YAML text. It never rewrites the description or asks for the same mapping a second time.
A binding is mounted if every request that its callers make can be turned back into the
input that they gave. That holds for these forms of `input`:

- A member map. A member can fill several places, which must then agree. A `const` slot is
  checked, and is no part of the input: a request with another value is a 400. The operation
  has to state its input, as an object or as `false`. Otherwise the mount is refused, since
  nobody could tell what the map leaves out.
- No `input` at all, or `$`. The input is then the native request, with `path`, `query`,
  `header`, `cookie`, `body` and, in OpenAPI 3.2, `querystring`.
- An expression that puts the whole input into the body. It is a string in the binding's data:
  `"input": "{\"body\": $}"`.

Any other expression is refused. For whole text and raw bytes the reader takes the single
media entry of the request and checks the operation schema and any explicit media choice.
Where the source declares several media types for a success, `choose` finds the one for a
request among those that this package writes: JSON, text and raw bytes. The binding's
`responseMedia` is the preferred one, and otherwise JSON. The notes name every other one.

An `output` is read where it is a member map, such as
`{"body": "*", "header": {"ETag": "etag"}}`. The operation's value is taken apart the same way. If
the source requires a header, the output has to have its member. An expression is refused, and so is a
map that leaves out a member which the output requires: no success could be answered. The notes name
what is known only when a result is there, such as an optional member without a place, or a text that
no header field can hold.

Where something is open, the reason for the refusal names the decision, and `Mount` states
it:

```rust,ignore
use openbindings_openapi_exposure::{Loss, Mount, Mounts};

let picked = Mount::binding("picked")
    // The source declares an optional parameter that the binding does not fill.
    .accept(Loss::Parameters)
    // The source declares only `2XX`, or several successes.
    .success(201)
    // The server URL has a variable in its path.
    .server_variable("base", "shop");
let routes = Mounts::new(&document, [picked])?;
```

A request that has such an unfilled parameter is refused with 400, and the reason names it.
There is an exception where one name can be two things. If the binding reads `page` as a part of
`filter`, an object that takes any name, a caller who means the unfilled parameter `page` is read
so too. Likewise a cookie is not refused if a member or a key is the whole `Cookie` header.
`routes.notes()` names both sides of each such case when the route is mounted. The members of an
unfilled object are read from its schema as the kind does it, through `$ref`, `allOf`, `anyOf` and
`oneOf`. Where that leaves other names possible, or the schema cannot be read, a pair with such a
name is not known as a part of it, and a note says so.

`arrayFormat` may stand in the binding for such an unfilled parameter in the query. For any other
place the mount is refused. If the adapter `openbindings-openapi` refuses every call of a binding,
the route is mounted all the same, since another client can send the request, and a note gives the
adapter's reason.

A server variable without a stated value has its default. `routes.notes()` names every accepted loss, every default that a path depends on, and each place where the source
and the operation do not allow the same values or that cannot be told. If they have no type
in common, the mount is refused.

The other answers come from the source as well:

- `target.refuse(&why)` gives the reason of a refused request in the form that the source
  declares: as text, as problem details, or with the status alone. Where the source does not
  declare the status, the caller receives the reason as text, and the notes name the status. If the
  source declares any other form, it is an error, and the notes say so beforehand. Then
  `failure` can answer in that form. If the binding's `failure` lists the status, callers would
  read the reason as a value, so it is an error too. Then answer with `failure` and another declared
  status, or with `outcome` and a value.
- `target.failure(answer)` gives your own answer back if the source declares it: its status, its
  media type and every required header field. A 3xx with a `Location` is an error, since callers can
  follow it and take what they find for a value.
- `target.outcome(status, value)` gives a value with a status that the binding's `failure`
  array lists. It is an error where the source requires a header field with that status, which no
  value fills, and the notes name the status.
- `target.security()` gives the security requirements that apply, as the source writes them. An
  operation's own list replaces that of the document. An empty list asks for no login, and `{}`
  among others is a call without one. The host looks up the schemes, and checks the login and its
  scopes.

Many sources declare one JSON error of their own for `default`. Then `refuse` is always an error, and
the host writes the reason in that form:

```rust
use http::{HeaderValue, Request, Response, header};
use openbindings::{Document, JsonLimits};
use openbindings_openapi_exposure::{Mounted, Mounts, Refused, Undeclared};
use serde_json::json;

fn refuse(target: &Mounted, why: &Refused) -> Result<Response<Vec<u8>>, Undeclared> {
    target.refuse(why).or_else(|_| {
        let error = json!({"error": {"message": why.message}});
        let mut answer = Response::new(error.to_string().into_bytes());
        *answer.status_mut() = why.status;
        let media = HeaderValue::from_static("application/json");
        answer.headers_mut().insert(header::CONTENT_TYPE, media);
        target.failure(answer)
    })
}

let any = json!({"application/json": {}});
let source = json!({
    "openapi": "3.1.2", "info": {"title": "Shop", "version": "1"},
    "servers": [{"url": "https://shop.example"}],
    "paths": {"/orders": {"get": {"responses": {
        "200": {"description": "The orders", "content": any},
        "default": {"description": "The shop's own error", "content": any}
    }}}}
});
let obi = json!({
    "openbindings": "0.2.0",
    "operations": {"listOrders": {"input": false}},
    "sources": {"api": {"kind": openbindings_openapi::KIND_31, "data": {"document": source}}},
    "bindings": {"picked": {"operation": "listOrders", "source": "api",
        "data": {"path": "/orders", "method": "get", "input": {}}}}
});
let read = Document::parse(obi.to_string())?.validate()?;
let mounts = Mounts::new(&read.conformant().unwrap(), ["picked"]).unwrap();
assert!(mounts.notes().iter().any(|note| note.contains("400")));

let (parts, ()) = Request::get("/orders?colour=red").body(())?.into_parts();
let target = mounts.find(&parts.method, "/orders").one().unwrap();
let why = target.decode(&parts, "/orders", b"", JsonLimits::default()).unwrap_err();
let answer = refuse(&target, &why)?;
assert_eq!(answer.status(), 400);
assert!(answer.body().starts_with(br#"{"error":"#));
# Ok::<(), Box<dyn std::error::Error>>(())
```

An API key in the query is no part of the input. `target.query_keys(&parts)` gives the
name of its security scheme with the text that the caller sent, and `Mounts::notes`
names the scheme when the route is mounted. The host checks the key. A key in a header or
a cookie does not affect the decoded input either, and the host reads it itself.
A request that has one key twice, wherever it stands, is refused with 400.

A key and a declared parameter can have the same place and name, and either can then supply
it. If the binding fills that parameter, the mount is refused, because a caller's login could
otherwise become a member of the input. If it does not, what arrives there is the key. If the
source requires that parameter, a request without the key is a 400 that names it, also where
the security has an alternative without a login: no caller can send that call.
The same holds for an object whose members have names of their own in the query or in
cookies: the mount is refused if its schema names a member like the key, or gives every other
member a type. If the schema leaves other members open and says nothing of them, a pair with
the key's name is the key, and `Mounts::notes` says so.

A security scheme that stands outside the source could be any key. If the binding maps
a parameter outside the path, the mount is refused and the reason names both, because
the key could supply that parameter. Otherwise the route is mounted, and `Mounts::notes`
names the scheme.

A header parameter named `Cookie` gives the whole field as the caller sent it, with
every cookie in it. A cookie API key or a cookie parameter that the binding fills would add
to that field, so either is refused beside it. A mapped cookie does not stand beside a header
API key named `Cookie` for the same reason. A caller's HTTP can send its own `User-Agent`,
which arrives as an optional member there where the caller gave none. The notes say so.

A query array declared with `style: pipeDelimited` and omitted or false
`explode` arrives in one pair. For example, `color=blue%7Cblack` supplies
`["blue","black"]`. The reader decodes the query once, so `color=%257C`
supplies `["%7C"]`. The separator cannot also stand for a pipe in an item. A `|`
that is not percent-encoded separates too, but a value with both gets 400. A `+` is a space.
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
| Address | `POST /<key>` with the input as the JSON body, or a method and a path. See "Methods". Each part of a path is fixed text, one `{member}`, or both, and the name in braces is always the member's own |
| Path, query, header, cookie | A string, number, integer or boolean, or a list or an object of them in the styles that the table there allows. Any value as JSON. See "Members outside the body" |
| Body | Whole text or binary as above. With JSON, the whole input, one member (`Place::body`), or every member without another place. With a method whose members go into the body (see "Methods") and no member placed elsewhere, the whole input is the body at any path: `Place::at("POST", "/orders")`. A call without input then has no body, and `{}` has the body `{}` |
| Success | One text, binary or JSON value, no value, or several as JSON Lines or server-sent events. It can have several representations, and members of the output in the header. The author chooses each status. An operation that states no output can give a value or none and so has both statuses, and one whose output is `false` has only that of `Place::empty` |
| Failure | Refusals here are 400, 404, 406 and 415. 400 is a request that does not say an input of the operation, also one with a query parameter that the description does not have. 404 is an address that `Place::except` leaves out, 406 a request that takes none of several representations, and 415 a body with an unsupported media type or content coding. The host states its own for each operation. `outcome` is a value that comes with a failure status, such as a "not found" that the operation's output declares. No failure can have that status here, though a range such as `4XX` or `default` may stand beside it. A schema in a stated failure can refer to a shared schema of the document as `#/schemas/<name>`, or as the OpenAPI document names it. A reference that leads nowhere is refused. What `failure` sends is compared with the media types and required headers of the Response Object that `fails` states, and its content is not compared with the schema. If `fails` states the status of a refusal here, `refuse` writes the stated form: text, no content or problem details (RFC 9457). With any other form it is an error, and `notes` names it |
| Sign-in | The host's own Security Scheme Objects, as under Logins. State the answer 401 for each operation with `fails`: `notes` of the description names each one without it |

### Methods

| Method | OpenAPI | Members without a place of their own | What is special |
| --- | --- | --- | --- |
| PUT, POST, PATCH | 3.1, 3.2 | JSON body | |
| GET, DELETE, OPTIONS | 3.1, 3.2 | query | A body is the author's word, as `Place::body` or `Place::whole_body` |
| HEAD | 3.1, 3.2 | query | The same, and an answer has no content |
| TRACE | 3.1, 3.2 | query | No body, header field, cookie or login |
| QUERY | 3.2 | JSON body | Every request has a body |
| Any other, such as `COPY` | 3.2 | JSON body | Listed under `additionalOperations`, in the letters that are sent |

- **Capital letters count** (RFC 9110 §9.1). `Place::at("get", ..)` is another method than GET, and `notes`
  says so. A name that is no single token is refused, and so is CONNECT, which opens a tunnel.
- **OpenAPI 3.1 has no place for the last two rows.** `describe_for` with `Edition::V31` names each such
  operation and refuses. It never writes another method in its place.
- **A body with GET, HEAD, DELETE or OPTIONS.** OpenAPI allows it, and says for GET, HEAD and DELETE that
  it SHOULD be avoided if possible. HTTP gives it no general meaning (RFC 9110 §9.3), so a server or a
  proxy on the way may refuse such a request, and `notes` says so.
  An existing binding whose source declares such a body is mounted, with the same note.
- **HEAD.** The operation's output is `false`, or each of its members has a `Place::response_header`.
  Refusals and failures have a status and header fields alone. Content that `fails` states stays in the
  description, and `notes` says that callers never receive it. An operation at HEAD and one at GET are two
  operations, and nobody checks that they agree. In an existing source, content that is declared for HEAD
  is never sent.
- **HEAD beside GET.** A general-purpose server supports both (RFC 9110 §9.1), and this crate does not add
  HEAD to a GET. The host answers HEAD as its GET without the content. It looks for HEAD first, and for
  GET if there is none. Such a host also adds HEAD to `Allow` wherever `Found::Method` has GET, as
  `Found::Method` names only what is mounted.
- **OPTIONS.** Browsers ask with it before some calls to another origin (CORS). A host that answers these
  itself has to tell them apart from calls of an operation there.
- **TRACE.** HTTP forbids content and sensitive fields (RFC 9110 §9.3.8). Nothing tells which fields are
  sensitive, so the kind sends no header field, cookie or login at all. Many servers and proxies refuse
  the method, and browsers send none.
- **QUERY** asks with its content (RFC 10008). A call that says nothing for the body cannot be sent, so
  it is refused for an operation without input. `notes` names what callers can no longer leave out.

`Unfit` gives every other shape a reason and says whose limit it is: OpenAPI's, the kind's, this
package's, or a mapping that does not fit. OpenAPI 3.0 and Swagger 2.0 are called by the
adapter and not written or served here.

**What cannot be said with this crate,** though OpenAPI or the kind may allow it:

- a list or an object inside a list or an object outside the body, other than as JSON
- the whole query string as `application/x-www-form-urlencoded`. It is not there yet, for a new address
  or an existing binding, and comes with the readers for forms
- two fields of one part of a path without fixed text between them
- a member in two places, or a constant that the caller does not see
- a place for a member that the input's schema names only under `allOf`, `anyOf` and the like
- a member as one of the header fields that the request states itself or that belong to the connection or
  a proxy, such as `Content-Length` and `Host`, or as `Content-Encoding`, or in a new address as
  `Cookie`
- forms, multipart, file metadata, several representations of a request, and weights of the server's own
  for those of an answer
- a result in the content of an answer to HEAD, any data in a TRACE request but its path and query, and
  CONNECT. See "Methods"
- several values as `json-seq` or in an answer that is not a success, and details of a failure
  after the first value
- an existing binding whose answer has several values. It is not mounted yet
- several inputs for one call, callbacks, webhooks and WebSocket
- that an operation always gives a value: a success without one is always described, apart from an
  answer with several values or with members in the header

**Schemas come from the one document.** A schema that lies outside it is not fetched, and there
is no way to pass it in: bring it into the document's `schemas` first. An absolute reference and
an `$id` stay as they are in both documents. A member can stand in the path, query or header only
if its type can be read in the document.

**Each schema means the same in the OpenAPI document.** What a schema refers to becomes a
component there. A name that OpenAPI does not allow gets a new one, in which `_` and two hex
digits stand for each byte that is no letter, digit, `.` or `-`. So `acme/Order` becomes
`acme_2FOrder`, and `notes` says so. If two schemas would get one name, the description is
refused. A schema with an `$id` is written once, as a component, and used from there.

**Members in several parts of a request.** The input's schema can say something of its members
together, such as `dependentRequired`, `maxProperties` or `oneOf`. What concerns the body alone
stands in the body's schema, and what concerns one parameter stands with it. A member that every
request has is counted as there. So with `maxProperties: 3` and one required member in the path,
the body has `maxProperties: 2`. What is left is refused. Either it concerns several parts, and OpenAPI has no
place for it, such as "a `limit` in the query needs a `filter` in the body". Or this package does
not find a part that can say it, and the refusal says that this is the package's own limit. The author can
accept `Loss::Constraint`: the OpenAPI document then allows requests that are no
input, and the OBI still says it. For an existing binding, `Mounts::notes` names such a constraint,
and the host's own check of the input decides. A place where the whole input is the body loses nothing. A regular expression for member names is
judged only if it is fixed text with or without `^` and `$`. Any other one needs the same word, and
so do an `enum` or `const` of whole inputs, a schema with an `$id` around the members, one that
refers to itself, and one more than 32 schemas deep.

Texts of the whole input, such as its `title`, are left out of such a description, and `notes`
names them.

## What is refused, accepted and named

- **A value would arrive as another value.** Refused, unless the author accepts the `Loss`: a call
  without input that arrives as `{}`, an empty list or a `null` that arrives as left out,
  or members without a place. The same holds for a constraint that no part of the request, or of an answer
  with members in the header, can say (`Loss::Constraint`). An accepted loss stands in `notes`. For a list in the query:
  if the input requires it, callers cannot send it empty, so it is not refused and only named. If it is optional
  and may be empty, it needs `Loss::Blank`, and so does every list whose items may be `null`. An
  object outside the body follows the same rule. Under `Style::reserved` a text such as `%2F` arrives
  as `/`, which needs `Loss::Escapes`, and one such as `%FF` gets 400.
- **Callers cannot send a value.** The kind refuses it before anything is sent, such as an empty text
  in a path. It is named in `notes`.
- **A request has a query parameter that is not described.** It gets 400 and the operation is not
  called. Ignored, a misspelled `limit` would give the caller another answer than the one asked for, and nobody
  would notice. A header field that is not described is ignored, because browsers and proxies add their own.
- **A request fits two operations.** Refused. `/orders/{id}` and `/{id}/events` both fit
  `/orders/events`. With `except` on both sides that request reaches neither and gets 404. A fixed
  path beside a template of the same description is allowed, because OpenAPI matches it first
  and callers do not send that value with the same method. A host with a router of its own does the same.

An operation can have several addresses in one set, each with a binding of its own. Callers are told to
prefer them in the order given (`preference` 0, -1 and so on), so the first is the usual one. A
caller may still ask which one to use, as `ob` does. A set gives one
OpenAPI document. Several registrations have one each, and joining them is not offered. An
address is described with every form of answer that it has. A host that answers in yet another
form does so beyond the description.

No method, safety or effect is read from a name. A caller may send GET, HEAD, PUT, DELETE, OPTIONS,
TRACE and QUERY again after a lost answer, so the method is a promise of the author. Nothing is known
of a method that OpenAPI has no field for, so callers take it for neither safe nor repeatable.

A description holds no source, binding, extension or unused schema of the original OBI. It does
publish the texts, schemas and examples of the exposed operations, and everything in `Address`, as they are.
