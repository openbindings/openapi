# Changelog

## Working draft

- Add `PreparedSource::description`, which gives the source's description as the client read
  it. It is `None` when the source cannot be used, and `PreparedSource::error` says why.

- In `openbindings-openapi-exposure`, a request whose JSON has half of a surrogate pair in a text or
  a member's name gets 400, as one with a member twice does. Before, the host got a text that it
  could not read, and an answer that held it failed.

- In `openbindings-openapi-exposure`, `Place::at` takes every HTTP method but CONNECT. QUERY and
  methods that OpenAPI has no field for, such as `COPY`, are described in OpenAPI 3.2, the latter under
  `additionalOperations` in the same letters. `describe_for` names and refuses both for 3.1. HEAD is for
  an operation without a value, or with every member of its output in a header field. QUERY always has a
  body, and TRACE has a path and a query alone. `Place::whole_body` is new. With it or `Place::body` the
  author states a body for GET, HEAD, DELETE or OPTIONS, which was refused as a limit of OpenAPI, though
  OpenAPI allows it. The notes say that HTTP gives such a body no general meaning.
  Existing bindings with these methods, with `additionalMethod` and with such a declared body are
  mounted. A key under `additionalOperations` that OpenAPI does not allow there, such as `GET`, no longer
  keeps requests from a path template. `Place::empty` can be 200 where the output is `false`.

- In `openbindings-openapi-exposure`, an answer can have several representations.
  `Place::also_respond_as` states them, and `choose` finds the one for a request from its `Accept`
  before anything is called, or refuses with a described 406. It gives a `Reply`, which writes the
  answer with `Vary: Accept`. An existing source with several media types for a success is mounted and
  answered in the same way. One JSON value beside several values needs the new `Loss::LateFailure`,
  since such a call can fail after it has run, and the description says so.
  `Place::response_header` puts a member of the output into a header field, and an existing binding
  whose `output` is a member map is mounted, unless the map leaves out a member that the output
  requires.
  `failure` takes the host's whole answer in place of a status, a media type and a body, and is an error
  if the declared Response Object has other content or requires a header that is missing. Before, it
  gave back answers that contradicted the description. A 3xx with a `Location` is an error too, since
  callers can follow it. So is `Mounted::outcome` where the source requires a header field with the
  status. `Exposed::refuse` gives a `Result`, and both
  `refuse` write the form that is declared for the status: text, no content or problem details. They
  are errors where another form is declared, which the notes name. The most specific declared media
  type decides that form, and a failure stated twice for one status is refused.
  `answer`, `item` and `outcome` are errors for JSON that callers could not read back as it was: an
  object with one member name twice, or a text with half a surrogate pair.

- In `openbindings-openapi-exposure`, a delimiter in the fixed text of a path is another text than
  the same character percent-encoded (RFC 3986 section 2.2), so `/x/a,z` is no request for
  `/x/a%2Cz`. A list whose `prefixItems` have another type than its
  `items` is refused where texts hold its items, and a `null` among them needs `Loss::Blank`. The
  body cannot be mapped to a member named `*`, which stands for every other member. `Mounts::new`
  compares every declared answer that a range in the binding's `failure` reaches with the output.

- In `openbindings-openapi-exposure`, the limits given to `decode` hold for the body as it was
  sent, whatever the mapping or the media type, and in the same way for each value outside the
  body. What the mapping adds, a level, a member's name and some bytes, is not counted, so the
  input can be that much larger than the limits. A body mapped to a member at the exact depth
  could stop the host.

- In `openbindings-openapi-exposure`, `Mounts::notes` names a body that the source lets callers leave
  out, though the operation needs members in it. Such a request was refused before, and nothing
  said so to the author.

- In `openbindings-openapi-exposure`, `Mounts::find` gives a `Found`, as `Exposures::find` does, so a
  host can answer 405 with the methods of the mounted bindings. `Found::one` gives the operation
  alone. `Found` now has the operation as its type parameter and the methods as values.
  `Mounts::targets` is new, and `clashes` takes existing bindings as well, both kinds
  together as `Set`. A `Target` has `owner` and `operation` in place of `what`, `reserved` has the
  paths that a source keeps from it, and `reassigned`
  hands both targets to `same`. `Exposed::item` is an error where an address answers with one
  value at most. `Mounted::refuse` is one where the binding's `failure` lists the status, since callers
  would read the reason as a value. A refusal of two places that do not agree names both.
  `At`, `Limit`, `Refused` and `Unfit` can grow, so a `match` on the first two needs a fallback. The
  README begins with a complete program.

- In `openbindings-openapi-exposure`, the OpenAPI document no longer leaves out a schema or a
  constraint with a note. What the input says of members in the body, or of one parameter,
  now stands there. What no part of the request can say, or where this package finds none, is
  refused until the author accepts the new `Loss::Constraint`. `Mounts::notes` names it for an
  existing binding. Absolute references and `$id` stay as they are, a component name
  that OpenAPI does not allow gets one that can be read back, and a schema in a failure
  stated with `Place::fails` brings what it refers to. A reference that leads nowhere is refused.

- In `openbindings-openapi-exposure`, the logins of a set are stated once, with
  `Exposures::logins`, for descriptions and for reading alike. `Logins` holds several schemes and
  requirements with scopes, and `Logins::one` takes the place of `Address::sign_in`.
  `Place::security` and `Place::public` state what one operation needs. An API key in the query is
  now described, left out of the input, and given to the host by `Exposed::query_keys`. A key whose name a
  member could have is refused, and so is a scheme outside the description beside such a member,
  and a request with one key twice. Fields that only
  OpenAPI 3.2 has are refused for 3.1, in a failure and in a security scheme.

- Use the SDK at `1db9df70` in the adapter, examples and Worker harness. When a caller has to
  choose among bindings, the SDK's own operation invoker lists every candidate, however many
  there are. A call or preflight whose error is longer than `max_error_bytes` still ends with
  `ERR_EXECUTION_FAILED`. `Invocation::with_selected_binding` ignores an empty string.

- Use the SDK at `8ae66caf` in the adapter, examples and Worker harness. An invocation now
  reports that input is closed before any output committed after it. The adapter lets that
  report go out before the first record of a response, so it still reads no record ahead of
  the caller, and none follows a cancellation. An error raised before the provider's
  preflight starts, such as a long list of bindings to choose from, is now limited by
  `max_error_bytes` as well. A value sent after input is closed is refused as closed
  whatever its size.

- `openbindings-openapi-exposure` reads and describes the parameter styles of OpenAPI, with and
  without `explode`, for plain values, lists and objects of them where OpenAPI gives them a clear
  form, and parameters with a JSON or text `content`. `Style` states one for the new `Place::path_as`, `query_as`, `header_as` and
  `cookie_as`. `Place::cookie` takes one cookie, and `Place::querystring` the whole query as
  JSON or text (OpenAPI 3.2). A form as the whole query is not there yet. A part of the path can
  mix fixed text with fields, such as `{id}.json`, and a query in the path belongs to the
  address. Two members that a request could not tell apart are refused when the mapping is made.
  `At::Cookie` and `Loss::Escapes` (for `allowReserved`) are new.

- In the same crate, a list in one query pair is split before it is percent-decoded, so
  `a,b%2Cc` is `a` and `b,c`. A `pipeDelimited` list takes a `|` that is not percent-encoded as
  its delimiter and a `+` as a space, where both were refused with 400. A value with both a `|`
  and a `%7C` is still refused, since nothing says which of the two is data. Several `Cookie` lines
  are read as one, and so are several lines of a header field that holds a list or an object in
  the style `simple`.

- `Exposed::decode` reads members outside the body with the limits that the host passes. Before, a
  host with higher limits than the default could be made to panic by a large request.

- In `openbindings-openapi-exposure`, refuse `Place::header("Cookie", ..)`, in any letter
  case. The member would hold every cookie that the caller sends, and OpenAPI leaves the
  effect undefined. An existing binding that maps a header parameter of that name is still
  read, as the kinds send its value as supplied (OA31-072).

- `Mounts::new` accepts a binding whose effective security has an API key in the query. The
  key is no longer read as an unknown parameter. `Exposed::query_keys` and
  `Mounted::query_keys` give the name of each security scheme with the text that was sent, for
  the host to check. A security scheme that the source does not hold stops a mount only where
  it could be a key for a mapped query or header parameter. The new `Mounts::notes` names it
  otherwise.

- `Mounts::new` accepts more existing bindings, and each refusal names the missing decision.
  New are an absent `input`, `const` slots, a member at several places, `{"body": $}` beside
  declared parameters, `failure` arrays, `x-` members, YAML and JSON text as the source
  document, server variables, cookies, a whole query and a query in the Paths key. `Mount` holds the author's decisions: accepted losses, the
  status of a success and the values of server variables. A binding's key alone still works.

- Add `Loss::Parameters`, for an optional parameter or body that an existing binding does not
  fill. A request that has it is refused with 400. Where its name is also read as a part of a
  member, or the whole `Cookie` header can hold it, it is not refused, and `Mounts::notes` names both.
  The binding may state an `arrayFormat` for such a parameter in the query. `Mounts::notes` also names
  a binding whose every call `openbindings-openapi` refuses.

- Add `Mounted::{refuse, failure, outcome, security}`. `Mounts::notes` now also names each
  difference between the schemas of the source and the operation. A text body whose two
  schemas differ is no longer refused for that alone.

- `notes` of `Exposures` and `Mounts` also name an object whose schema allows members of an
  unknown type, which are answered with 400, an optional member as `User-Agent`, and more texts
  that a header field or a part of a path cannot hold.

- A path of the source that cannot be read no longer stops a mount. Only its own addresses
  reach nothing. One whose template cannot be split into its fields still stops the mount of a
  path with the same method that it could overlap.

- `Mounts` gives a request to a template also where the source has a fixed path of that address
  with other methods only. Callers send such a request (OA31-092). It reached nothing before.

- `Mounted::outcome` takes a 401 that the binding's `failure` lists, also as `4XX`, where the
  source asks for no login. Where it asks for one, callers read a 401 as a request to sign in,
  and `Mounted::failure` now gives it. `Mounts::notes` names the cases in which they read it as a
  value all the same (OA31-124).

- `Exposed::declares` no longer says yes to a success or a 1xx beside `default`.
  `Exposed::failure`, `Mounted::failure` and `Mounted::outcome` also take a declared 3xx, which
  is final without a `Location` (OA31-046, OA31-113), and refuse content with a 304.

- In `openbindings-openapi-exposure`, `Exposures::describe` now generates OpenAPI 3.2
  with the 3.2 source kind. Use `describe_for(&address, Edition::V31)` to keep the
  previous OpenAPI 3.1 output. The 3.2 description can include an `itemSchema` for
  each JSON Lines record or server-sent event. Only the 3.1 binding needs
  `responseRecords` for those responses.

- In a supplied OpenAPI 3.2 URL query form, check nested URL form and
  sequence fields against the chosen or declared media type. A common
  text writer alone cannot establish that all alternatives accept a
  scalar. These checks account for contentEncoding on a string or its
  original array item. Refuse unsupported nested partMedia or arrayFormat
  choices even when an elected key supplies the field.

- For a supplied OpenAPI 3.2 URL query form with only one distinct
  set of required security schemes, check a query key that supplies a
  nested URL form member. This applies when the member declares only
  that content type with no other encoding settings, even if another
  member has a media choice or multiple scheme names share the key.
  The key supplies text and needs an applicable contentEncoding. A
  coding beside a dynamic reference still counts for a direct string
  or a key.

- When an elected API key supplies a JSON header parameter, use the
  parameter's JSON encoding before checking the field bytes. A line
  break in a JSON string becomes escaped data (OA31-071, OA31-098).
- Refuse a known invalid or conflicting shared header before asking
  for a separate credential that cannot fix it. Direct input can still
  replace that header. Mask URI query values in the names shown when
  two credentials disagree.

- Refuse a credential of the wrong type for an effective security scheme at
  the destination even when a parameter supplies the field (OA31-127).
  Previously such a request could be sent after preflight had refused it.
  A parameter still replaces a credential of the correct type. The adapter
  does not compare or send the replaced value (OA31-098).

- Explain the adapter's pull choices and host diagnostics without citing retired
  rules. When the writer lacks support for a nested form, the remedy now
  identifies that limitation. A multipart field in a URL-encoded OpenAPI
  3.2 body has no place for its boundary. Its refusal now identifies the
  exclusion and the applicable rule. Neither case changes what is sent.

- Use the SDK at `e4ab1341` in the adapter, examples and Worker harness. Refresh
  the conformance copies from specification revision `d472be80`. The coverage
  notes and two references in the 3.1 format description changed. The request
  and response cases are unchanged.

- Send an OpenAPI 3.2 body or `content` parameter that is a sequence of items: JSON Lines, NDJSON,
  JSON text sequences and event streams (OA32-041). The value is an array of the items. Each was
  refused as not implemented. Pull offers it.

- Send an OpenAPI 3.2 whole query of text, a JSONPath or any other content (OA32-014). Text goes
  percent-encoded once, and content that is neither JSON nor text is a string in Base64 for its
  octets. The new binding member `querystringEncoded: true` sends content that is already
  percent-encoded. Each of these was refused.

- Refuse a string for a nested form in a field of an OpenAPI 3.2 whole-query form, unless its schema
  declares a `contentEncoding` (OA32-030). A nested form is written from an object. The string was
  sent as its own text, as if it were encoded content, and still is where the coding is declared.

- Refuse a list field of an OpenAPI 3.2 form whose item schemas have no type in common, in a body or
  a whole query (OA32-020). With some values of `contentType` its items were sent.

- Send a `content` parameter of any media type in a path, query, header or cookie: other text as
  text, and the rest as the octets of a Base64 string (OA31-063, OA31-073). Only JSON and
  `text/plain` were sent. `application/linkset` outside a header is refused as excluded (OA32-032).

- Send an array inside a Swagger 2.0 array, each joined by the `collectionFormat` at its own depth
  (OA20-022, OA20-023, OA20-025). A target that declares one was refused, and so was one whose
  `items` give no known `type`. Pull offers both.

- Read an OpenAPI 3.1 or 3.2 description in which a schema's `$id` is the address of the document
  (OA32-010). Nothing of it could be pulled or called.

- Take the items of an array in an OpenAPI 3.1 or 3.2 form only from the `anyOf` and `oneOf` entries
  that admit an array (OA32-020). A list with an entry for null was refused as conflicting in 3.2,
  and `items` beside another type could refuse a field. A `contentEncoding` in such `items` was
  applied to the list, and is not any more. Such `items` do not set the default media type of the
  list either, in OpenAPI 3.0 too. The default can become `application/octet-stream`, so `[1]` in a
  URL-encoded form of OpenAPI 3.1 can be refused that was sent. A field with a `style`, `explode` or `allowReserved` that only
  `patternProperties` declares goes out whatever types those schemas have.

- Send a body under any `multipart/*` type in OpenAPI 3.2 from an array with one item for each part,
  and `multipart/form-data` from an array of objects with one member each, which keeps the order and
  lets a name repeat (OA32-042). `partMedia` and `filename` then name positions. `partHeaders` in the
  native request and in a member map gives the headers that the description declares for parts
  without names (OA32-043), such as `{"partHeaders": {"/0": "links"}, "body": "parts"}`. A part can
  hold `multipart/*` content with choices and headers of its own (OA32-030), or the items of a
  sequence such as `application/jsonl` (OA32-041). A string for such a part is sent where a coding is
  declared for it, and cannot be sent otherwise. Pull describes these bodies as arrays, and names
  each header a part declares with the `partHeaders` slot for it (`part-header-required`,
  `part-header-not-given`). They were refused.

- Pull leaves out a required OpenAPI 3.2 body of parts without names whose schema admits no array as
  `form-body-non-array` (OA32-042). It said that the schema admits no object.

- Send a nested URL-encoded form in an OpenAPI 3.2 form part that declares no `encoding` for it
  (OA32-030). It was refused as not supported.

- Refuse a string without a declared coding inside a nested form or nested `multipart/*` content of an
  OpenAPI 3.2 form part, where its media type is a sequence, such as `text/event-stream`, or a form
  (OA32-030, OA32-041). A field of a nested URL-encoded form was sent as its own text. A part of
  nested `multipart/*` content was sent as text under a `text/*` type and otherwise as the octets of
  its Base64, so `[["YWI="]]` under `application/jsonl` went out as `ab`. A number or a boolean under
  `text/event-stream` was sent as text in both, and an array of such values in a field was sent as
  one field for each. These are refused too.

- Refuse a part of nested `multipart/*` content in an OpenAPI 3.2 form part whose Encoding Object
  requires a `Content-Transfer-Encoding` and lists several codings without `7bit` (OA32-026). It was
  sent under any media type, without a coding.

- Refuse a Swagger 2.0 path parameter with empty text where it is only a part of its segment, as in
  `/a/p{q}/x` or `/a/{q}.json` (OA31-068). `""`, `[]` and `[""]` were sent to another resource. A
  parameter that fills its segment refused them already, and so did OpenAPI 3.x, which now gives the
  code `path-segment-empty` in place of `path-dot-segment`.

- Refuse any value but an array for a named field of an OpenAPI 3.2 form or whole-query form whose
  media type is a sequence of items (OA32-041). `application/jsonl` sent a string as the octets of its
  Base64, or as its own text in a URL-encoded form, and `text/event-stream` sent a string, a number or
  a boolean as text. Pull leaves such a field out of a request body, and the operation where the form
  requires it.

- In each of these OpenAPI 3.2 places, send a string for which a coding is declared as before
  (OA31-084, OA31-085). It goes out as its own text, or in a multipart part under `7bit`, `8bit` or
  `binary` as the octets of its Base64. Its schema declares the coding with `contentEncoding`,
  wherever OA32-020 finds the schema, or, for a multipart part, a `Content-Transfer-Encoding` header
  whose schema requires one coding does. An `anyOf` or `oneOf` declares none unless each entry states
  types (OA32-020). A string that was sent there by such a coding is refused now.

- Read neither a coding nor item schemas from an `anyOf` or `oneOf` in an OpenAPI 3.2 form where an
  entry states no type (OA32-020). Requests change. With `{"anyOf": [{"type": "string",
  "contentEncoding": "base64"}, {"maxLength": 9}]}` a string went out as encoded text with
  `Content-Transfer-Encoding: base64`. Now its media type alone decides: `text/plain` sends it as
  text, `application/octet-stream` sends the octets of its Base64, and JSON sends it with its quotes.
  An item of an array is written by its own JSON type where only such a keyword describes it.

- Send an OpenAPI 3.2 form field that was refused only because of what such a keyword holds: two
  codings, a coding beside another one outside it, or items with no type in common.

- Pull an OpenAPI 3.2 description where the schema of a form field refers back to itself through
  `anyOf`, `oneOf` or `allOf`. One such field ended the whole pull at `limits.schema_fact_depth`.
  The field is sent where the `$ref` stands in `allOf` alone, or has a `type` beside it. Where an
  entry of `anyOf` or `oneOf` refers back and states no type, the call is still refused, now as
  `notSupported`, and pull leaves out the body and says so: OA32-020 does not settle what such an
  entry says.

- Note encoded text in a pull only where a call sends it (OA31-084, OA32-020). The note also stood at
  a field, or a list, whose coding only such a keyword declares, and at a list whose `items` follow
  `prefixItems`.

- Send a form part whose `text/*` type names `charset=us-ascii` when its text is US-ASCII (OA31-074).
  That includes the text of a string with a content coding. It was refused as not supported. Text with
  another character still cannot be sent.

- Keep two OpenAPI 3.2 documents that give one URI in `$self`, and refuse only what another
  document refers to by that URI (OA32-010). The adapter was refused when it was made, and with
  it every call.

- Find an OpenAPI 3.2 document by a `$self` that holds userinfo, and read the root of a document
  as the object a reference to all of it expects (OA32-009, OA31-020). Both were refused.

- Show no userinfo of a URI that names a security scheme, which an OpenAPI 3.2 requirement can do
  (OA32-022): not in a refusal, a title of a challenge, a pointer or a pull's report. The query's
  values are masked, as in a reference. The names a challenge asks for stay exact, and so does the
  target of a `context` remedy when only its display changes. If a target itself would reveal a
  protected value, such as a credential or a name from an input expression, the adapter shortens
  it. Check `Remedy::target_was_shortened()` before using a pointer to edit context. A shortened
  pointer identifies only a containing value.

- Say that a Path Item reference by a URI two documents claim "names two documents (OA32-010)" also
  in a call, as a pull does. The call said that no Path Item was supplied.

- Send an OpenAPI 3.2 form field whose `type` stands beside `anyOf` or `oneOf` when one combination
  of the entries leaves it a type (OA32-020), as with `type: string` beside `anyOf` of string and
  null. The first combination without one refused the field. A field declared twice in one body, by
  `properties` in two `allOf` entries, is read from both declarations. In rare cases its media type
  changes for that reason, or a request is refused that was sent.

- Send a nested `multipart/mixed` list in a field of an OpenAPI 3.2 form-data body, and a nested
  form in a field of a whole-query form, with the client this version uses (OA32-030). Such calls
  were refused. A media type range inside nested content is refused as `cannotBeSent`.
  Text beyond US-ASCII in a `text/plain` part of nested content is now sent as
  `text/plain; charset=utf-8`, where it was sent as `text/plain` (OA32-042).

- Send the braces of a Swagger 2.0 `basePath` as text (OA20-033). Such a description was refused.

- Report a declaration for which `graph_limits.layout_roots` left no room as this implementation's
  limit. It was called a defect of the description.

- Name a declaration that this implementation did not read before a file that the source did not
  supply, where an operation has both. The message named the declaration as a reference that could
  not be resolved, and could leave out the file.

- Give a parameter's location and a query style in a message as fixed text (`MessageSpan::Fixed`).
  They were values, so a host that hides a credential of one letter there cut it out of `query`.
  No sentence changes.

- Send a line break in a text field of a URL-encoded OpenAPI 3.0 or 3.1 body as CR LF also when
  the binding's `arrayFormat` names a member of the body (OA31-081). It was sent as given.

- Send a line break in an OpenAPI 3.2 text parameter in a query as given, an LF as `%0A`
  (OA32-018). It was sent as CR LF, the rule for 3.0 and 3.1 alone (OA31-081).

- Add the optional [`openbindings-openapi-exposure`](crates/openbindings-openapi-exposure/README.md)
  crate. From one statement of where operations stand it writes an OpenAPI 3.1 description with
  bindings for callers, and reads their requests. The adapter does not depend on it.
- Use the SDK at `f6d772cc`, whose names follow the specification's words. A host that uses the
  SDK beside the adapter changes them too; the SDK's changelog lists each one. The adapter's own
  API and its answers are unchanged.

- Read `querystringPartMedia` in an OpenAPI 3.2 binding. It chooses the type of a member whose
  `contentType` is a list or range in a form that is the whole query, as `partMedia` does in a
  body (OA32-014). Pull writes it. Without such a form it makes the binding unusable. The binding
  data was refused as invalid, and such a member could not be sent.

- Send a required Swagger 2.0 `Accept` header without a value as the types the operation
  produces, or `*/*` (OA20-032, OA20-041). Pull makes its member optional. The call was refused.
  An array parameter takes the same types whatever its `collectionFormat`, and after a
  redirect to another origin too, where the header was lost before.

- Refuse a Swagger 2.0 `host` that is no host with an optional port as an unusable server that a
  caller's `baseUrl` replaces (OA20-033, OA31-088), and name `/host` in the message.

- Say that `responses` must be an object, and refuse an empty literal query pair before the
  request is built where Swagger 2.0 does not allow it (OA31-023, OA20-024).

- Write a parameter number of up to 327 characters by default, the longest numeral of a number an
  expression can compute (OA31-050). The limit was 256.

- Report a parameter, request body or response that `result_bytes` left unread as this
  implementation's limit. It was called a defect of the description.

- Call an operation with a given token when the description leaves its OAuth flow broken, such as
  one without `scopes`. A call reads none of the flow (OA31-101, OA31-023, OA20-039). Without a
  token nothing is sent, and the question for it says where the flow is and what it lacks. A pull
  offers the operation and says so (`oauth-flow-unreadable`). It was refused and left out.
  The same holds for an OpenID Connect login without its URL (`openid-url-unreadable`).

- Disable only the alternatives that name a malformed security scheme, such as an API key without
  `name` or `in`, or a reference that cannot be resolved (OA31-023, OA31-098, OA20-037). The
  operation's other alternatives can be called, and the message says what the scheme lacks. Every
  operation naming one was refused. In 3.0 and 3.1 this includes a `type` that the edition does
  not define: a pull reports an operation with no other alternative as `excluded`, no longer as
  `implementation-unsupported`. In 3.2 a scheme's reference that needs a base URI the document
  lacks, or that is ambiguous, still stops every call of the operation (OA32-033), and the
  message says so.

- Quote every place that holds a name from the description, the binding or the input, as in `Correct
  the description at "/paths/~1a"` and `the item at "/tags/0"`, so that no line break in a name
  reaches the message.

- End a cancelled pull or call inside the description of one operation that it cannot represent.

- Let the type of a body fill a Swagger 2.0 `Content-Type` header parameter, a required one too
  (OA20-031). A value given for it beside a body must name the same type, and one field is sent.
  Without a body the value is sent as given. An `enum` entry compares as a media type, so
  `Application/JSON` lists `application/json`. Any value, and any operation requiring the
  parameter, was refused.

- Say "Give it a value" of a required parameter that a request leaves out
  (`parameter-required-absent`), and name the supplied security set that matches no
  alternative. A name in it that the operation has no usable login for is counted, never repeated.

- Let a stream read one record or event at a time go on for as long as the caller wants. The
  limits of 4 MiB, 500,000 JSON values and, for a JSON sequence, 32 MiB of JSON text now hold for
  each record or event instead of the whole stream. A host that wants a total sets the new
  `limits.stream_bytes`. Every other response keeps its limits.

- End a call whose response nests too deep or holds too many JSON values with
  `openbindings.openapi.response`, as content that cannot be read (OA31-117, OA32-034). It was
  `ERR_EXECUTION_FAILED`, which stays the end of a response past a size.

- Let a response past `limits.body_bytes` whose content the call does not read end the call as its
  status says (OA31-117). An error keeps `openbindings.openapi.status`, a first 401 asks for
  credentials and a redirect is followed. Each was `ERR_EXECUTION_FAILED`.

- Call an OpenAPI 3.0 operation that lacks the `responses` its edition requires. The field says
  nothing about the request. The operation was refused and left out of a pull.

- Call an operation that holds a `$ref`, which no edition defines there. The call ignores it, and
  a pull says so (`operation-reference-ignored`). A `Transport` reads it before sending from
  `PreparedRequest::ignored_reference()`. An operation that declares no parameters, request
  body or responses beside it is still refused, and the refusal names what the `$ref` points to.

- Say of a call that failed after a redirect that the earlier request was already sent. An order
  answered with a redirect to a dead address read as if nothing had been sent.

- Say "The server answered with status 404, so the call did not succeed" of a response outside the
  2xx range, where the message was "The final status 404 is not a 2xx".

- Give a request body in a sequence format, such as `application/jsonl`, the class `notSupported`.
  OpenAPI 3.2 admits it and only this implementation does not send it. The class was `excluded`.

- Send an OpenAPI 3.0 form whose member has a `type` that is not one type name, such as
  `["string", "null"]`. In `multipart/form-data` a list leaves the member without a default
  media type, so its `contentType` types the part, and only a value supplied without one is
  refused. The whole body was refused unless the list was inline beside one concrete
  `contentType`. A pull offers the form without a member that cannot be sent.

- Send a multipart body whose Encoding Object requires a part header other than
  `Content-Type`. RFC 7578 allows a form part no such header, so the part goes without it, and a
  pull says so (`part-header-left-out`). The body was refused, also for a flaw in a header
  that is never sent or a reference to one.

- Send OpenAPI 3.2 content that is no sequence, such as JSON, whatever its `itemSchema` says, and
  form data whose schema describes an object also whatever its `prefixEncoding` and
  `itemEncoding` say. Those fields describe items that such content lacks. The binding was refused as `excluded`, a whole
  query with an `itemSchema` too, and a pull left such a response type out of `Accept`.

- Use an OpenAPI 3.2 `deepObject` parameter that declares an array beside an object without an
  `arrayFormat`. That style takes only an object there, so no array is ever sent. The
  binding was refused.

- Refuse a form member whose media type nobody chose with class `cannotBeSent`, in a body and in an
  OpenAPI 3.2 whole query. The class was `excluded`, which blames the kind although a `partMedia`
  choice makes the body sendable.

- Name the files of a `multipart/form-data` body in OpenAPI 3.x. The native request takes `filename`,
  keyed by form member, and a member map takes slots for it, as in
  `{"filename": {"file": "name"}, "body": "*"}`. Every binary part went as `filename="blob"`, and
  a text part without a name. A pull that adds a binding now says so for each member sent as a file,
  and gives the slot that would name it. A name that cannot be sent refuses the call as `file-name-unsendable`.

- Read a Swagger 2.0 response one record or event at a time, as it arrives, where the binding sets
  `responseRecords`. A response declared as a `file` stays one value.

- Call a Swagger 2.0 operation that lacks `responses`, or whose `produces` lists no type for a
  response that has a schema. A pull leaves the output of the second open and says so
  (`response-media-unlisted`). Both were refused.

- Ask for a base URL when a Swagger 2.0 description gives no server, because `schemes` is empty or
  its location is no http or https URI. The operation was refused.

- Compare a Swagger 2.0 binding's `responseMedia` with what `produces` lists, whether or not a
  response declares a schema. Without one the binding was refused.

- Refuse a Swagger 2.0 array of arrays whose items declare `collectionFormat: multi` as `unusable`.
  Only a parameter can have that format. It was refused as something this implementation lacks.

- Say what is wrong with the version of a Swagger 2.0 document at `/swagger`. The rejection named
  `/openapi`.

- Read a Swagger 2.0 description as far as its text allows (openapi-client). Schemes in capitals, an
  unquoted `swagger: 2.0` in YAML, an entry of `consumes` or `produces` that is no media type or is
  listed twice, an optional parameter without a type, `responses` with nothing but a key such as
  `2XX`, and an API key in a place other than a query or header no longer refuse the operation.

- Never send the credential of a login that was not chosen to fill a required parameter, in any
  kind. Such a parameter shares its field with an API key or, in Swagger 2.0, is `Authorization`
  beside a basic or OAuth 2 login. It took any credential held for the field, and it could also
  choose the login. Now it takes its own value or a credential of the chosen alternative. Without
  either the call asks for the choice or the credential, or is refused and names the parameter.

- Take a Swagger 2.0 `Authorization` header parameter beside a login that uses the same field. A
  supplied value takes the credential's place.

- Name what a chosen login still needs when its credential is missing, and name the stored key when it
  is empty and its Swagger 2.0 query parameter admits no empty value. The latter blamed the input.

- Describe each login of a credential request by its own scheme, also where several names share one
  credential. They all took the description of one.

- Take the binding's `media` for a Swagger 2.0 body or form whose only `consumes` entry is no media
  type. Without `media`, the refusal names the entry and where it is.

- Send Swagger 2.0 forms. The native request takes `formData`, and a member map slots for it. A form
  goes URL-encoded or as `multipart/form-data`, as `consumes` and its files decide. A file is
  Base64 in the input and takes its name from `filename` and its type from `partMedia`. An operation
  with a `formData` parameter was refused.

- Take one string, number or boolean for a Swagger 2.0 array parameter as its one item. It was
  refused.

- Send a Swagger 2.0 body whatever `consumes` lists. JSON is chosen beside other types, and where
  none is listed, unless the body's schema says a string or binary value that another type would
  carry as it is; then the binding's `media` chooses. Text goes as the string and any other type as
  the octets of its Base64. The preview sent only JSON, and needed `media` for an optional body
  beside another type. A pull no longer writes a `media` that a Swagger 2.0 description leaves open.
  It names the types listed.

- Offer only the Swagger 2.0 servers that context `server.url` can name when the URL it gives is none
  of them. With none left, the call asks for a base URL.

- Follow a redirect that repeats at another origin an API key written in the binding's path. The
  description publishes that key, so it is no caller's credential. The 3xx was the final response.
  A 401 after a redirect that left the key out says so.

- Name no possible rename in a pull that stopped looking for them. Past the limit on comparisons it
  could name one operation where a full search names two. The report now says that the search
  stopped.

- Add `PreparedSource::request_line`, which gives the method and path of one binding's request
  without input, context or network. A host can compare two versions and show that a `GET /orders`
  became a `DELETE /orders`.

- Answer `implicit_request_media` for a body under any method, so that a refresh can warn
  when its format comes open, such as that of a Swagger 2.0 DELETE. It answered for
  POST, PUT and PATCH only.

- Give one value for each record or event of a final 2xx in OpenAPI 3.0 and 3.1, as it arrives,
  where the binding sets `responseRecords` to `true`. It applies to JSON Lines, NDJSON, JSON
  text sequences and `text/event-stream`, and `$json` reads an event's JSON text. A pull of such a
  response says how to ask for it, in the note `response-given-whole`. The member was refused.

- End an OpenAPI 3.2 call whose content is cut off inside a malformed NDJSON or JSON text sequence
  record with `ERR_EXECUTION_FAILED`. That record had not ended, so the cut decides. The call ended
  with `openbindings.openapi.response` where a CR or a missing first separator had spoiled it.

- Ask for `media` where a patch document type, such as `application/json-patch+json` or
  `application/xml-patch+xml`, stands beside another declared type, under any method. A
  POST declaring JSON Patch and `text/plain` was sent as JSON Patch. In OpenAPI 3.2 a QUERY
  body and a body of a method under `additionalOperations` follow the PATCH rule too, so a
  sole `*/*` there no longer goes as `application/json`. A 3.2 type this adapter does
  not write, such as `application/jsonl` or `multipart/mixed`, counts among the declared
  types, and the adapter no longer sends another type because of it. A pull offers no
  binding for a required body that needs `media`.

- Refuse an OpenAPI 3.2 whole-query member whose `contentType` is a list of different kinds of
  type or a range. The binding's `partMedia` chose its type, and it makes a body's
  choices only. The adapter reads no choice for a whole query yet, so such a member
  cannot be sent. Leave it out where it is optional.

- Refuse a primitive or an array under `deepObject` in OpenAPI 3.2, whose style table admits an
  object alone, in a query parameter, a form and a whole query. It was sent as `name=value`,
  as OpenAPI 3.0 and 3.1 still send a primitive. A pull leaves out a 3.2 parameter or form
  member whose schema admits no object.

- Name `text/event-stream` in `Accept` in OpenAPI 3.2 wherever a response declares it. One declared
  only under an error status, a 204 or a `default` beside `2XX` was left out.

- Take a JSON response whose `Content-Type` leaves out the `charset` that `responseMedia` names, or
  names another. `responseMedia` of `application/json; charset=utf-8` refused a plain
  `application/json` answer. JSON is read as UTF-8 either way.

- Ignore an empty line in an OpenAPI 3.2 `application/x-ndjson` response, before, between or after
  its records. The call used to fail at the first one with `openbindings.openapi.response`.

- Give a `failure` rule the events of an OpenAPI 3.2 event stream that answers with an error status,
  as one array. The content could not be read before, so an array `failure` ended the call
  with `openbindings.openapi.response` and an expression saw no `$`.

- Follow a redirect that returns to the destination origin with the caller's query API key in its
  `Location`. The 3xx was the final response. The adapter still places no credential itself once
  a request has gone to another origin.

- Compare a renamed operation's schemas without writing out every path to a shared one, and hold all
  such comparisons of a pull to one total. A description whose schemas each refer twice to the
  next could keep a pull busy for minutes.

- Use the SDK at `aa7bffa2`, whose schema comparison reads two shared schemas once, however many
  paths lead to them. A pull that compared a description of a few dozen schemas, each naming the
  next one twice, could run for minutes or give no verdict. Answers are unchanged.

- Use the SDK at `31ed9fed`, where only `InvocationInput::close` finishes a
  caller's input. A call whose input handle is dropped before that ends with
  `ERR_CANCELLED` and sends no request. Before, the drop finished the input and
  the adapter sent the request. Close the input after its last value, also when
  the call sends none.

- `$$` in an expression is the whole input value for an empty array too. Building an object
  from an empty array changed that array, so `{'body': {'value': $$}}` over `[]` sent
  `[null]`. It now sends `[]`.

- An `output` expression that reads an event can call `$json(text)` for the JSON value the
  text holds, as in `data != '[DONE]' ? $json(data)`. Text that is not JSON fails with
  `openbindings.openapi.response`.

- A preflight refuses a binding whose required request body declares several media
  types and that names none at `media`, with the `request-media-unchosen` refusal
  a call that supplies the body gets. It used to answer ready, or ask for a server
  or a credential first.

- A preflight refuses a member map's constant that the client cannot write, as
  every call does: a form body in every OpenAPI 3.x kind, a 3.2 whole query, and a
  value in a `path`, `query`, `header` or `cookie` slot, including one that makes a path with
  a dot segment or a path another Paths key matches. It does so also when a server
  or a credential is still to be chosen, or when the input gives a required
  parameter. It used to answer ready or ask for context first. The adapter's
  README lists the cases a preflight still leaves to the call.

- A `request-unbuildable` refusal of a constant parameter names the parameter and
  no longer counts the sources the client has read, a number that changed between
  a preflight and a call.

- Read an empty Swagger 2.0 reply as success without a value where its response
  declares no `schema`. One labelled `application/json` failed after the request
  was sent, and one labelled `text/plain` gave an empty string.

- Return a Swagger 2.0 reply whose response declares `type: file` as Base64
  whatever its `Content-Type`. A JSON file came back as its value, a text file as
  text, and one in another charset failed after it was sent. Pull projects such a
  reply as a Base64 string and names no `responseMedia` for it, so an existing
  binding of a file operation reports a changed output.

- Send the `produces` of a Swagger 2.0 operation as `Accept` after a redirect to
  another origin, where a supplied `Accept` parameter is withheld. No `Accept`
  was sent there.

- Ask before a Swagger 2.0 call goes on without an optional login that its
  `Authorization` header parameter supplies in part. It was sent with that value
  and without the rest of the login.

- Send a Swagger 2.0 operation's `produces` as `Accept` when no response declares
  a `schema`, and on a HEAD request. It was left out. A `produces` entry with `q` now
  refuses such an operation too. A supplied `Accept` header parameter is the only
  `Accept` field, where two were sent.

- Require `media` for a Swagger 2.0 string or binary body under a sole `*/*` for
  every method but PATCH, not only POST and PUT, and also when `type` is a list
  holding `string`. Such a string was sent as JSON, in quotes. Pull withholds the
  body, and reports the JSON convention where it applies, for those methods too.

- Refuse a Swagger 2.0 body holding a `readOnly` property of an array item whose
  schema is at its position in an `items` list. It was sent. An item whose schema
  there refers to another file is refused too, since that file is not read.

- Ask before a Swagger 2.0 call goes to a server that the `schemes` of an
  operation in a referenced file declare, unless it is at the origin of the
  source's `location`. The call went there unasked, so the file could move it
  from `https` to `http`. Where the `location` gives the scheme or host of a server
  at another origin, only `server.baseUrl` names it. Its URL at `server.url` was
  accepted. The challenge offers every declared scheme that `server.url` can name.

- Use `https` for a Swagger 2.0 operation that declares it, else `http`, when
  context names no server. A call to an operation declaring both asked which to
  use. Context `server.url` still names a declared one, and `server.baseUrl`
  still replaces the base. Pull now also discloses such a default server on a
  loopback address.

- Send Swagger 2.0 path, query and header arrays under every `collectionFormat`:
  `csv`, the default, `ssv`, `tsv` and `pipes`, beside `multi` in a query. An
  operation declaring one was refused whole. An item holding the character that
  joins the items is refused before any request, and an operation declaring an
  array of arrays still is. An empty array is one empty value, so a query sends
  it as `name=` only with `allowEmptyValue: true`. Under `multi` it is refused
  even then, since nothing sent would tell it from an absent parameter. Pull
  writes `minItems: 1` on a `multi` array and on a query array without that
  permission, so an existing `multi` binding reports a stale input.

- Refuse a `null`, array or object supplied for a Swagger 2.0 path, query or
  header parameter that declares no array. A `null`, `[]` or `{}` was dropped
  and the request sent without the parameter. Supply no value to leave out an
  optional parameter. The 3.x kinds still leave such a value out.

- A preflight refuses a constant OpenAPI 3.2 form body or whole query that holds
  a member the client cannot write, as every call does. It used to answer ready
  or ask for a credential first. The adapter's README lists the constants a
  preflight cannot judge ahead of a call.

- A form member that a binding gives as a constant, and whose name or value
  holds a delimiter of its style, is refused as `body-unsendable` instead of
  `request-unbuildable`. The refusal names the constant in the binding data. It
  used to tell the caller to correct the input. A member taken from the input is
  refused as before. When the description of a constant's member holds a
  reference that does not resolve, the refusal names the description.

- An OpenAPI 3.2 form refusal no longer states an `arrayFormat` entry that the
  member's declared shapes do not allow. It names the value, and its code is
  then `body-unsendable` instead of `array-format-required`.

- Keep a Swagger 2.0 operation usable without its optional body when the adapter
  cannot choose or encode that body, such as a tar upload or absent `consumes`.
  Only a call that supplies the body is refused, before any request. Pull now
  offers these operations without the body. When an optional POST or PUT body
  mixes JSON with other types, a binding's `media: application/json` sends it.
  Required bodies keep their behavior.

- End a call on the complete response its host already holds when the host
  cancelled the exchange itself, for example at a deadline it keeps. Such a
  call sends nothing more: a redirect to follow or a 401 that asks for context
  still ends with `ERR_CANCELLED`, as does the caller's own cancellation.

- Pull reports a path whose `$ref` is malformed, such as
  `./paths/queries_{id}.yml`, as a fault in the document
  (`path-item-reference-malformed`). It names the path and the character at
  fault, and gives the corrected spelling where it can. Pull used to skip such a
  path without saying so. The report stays non-exhaustive, as before.

- A pull is no longer exhaustive when `paths` holds something it cannot read as a
  path or a method: a key without its `/`, a `$ref` beside the paths, `GET` in
  upper case, a field OpenAPI does not define that holds an object, or a path
  whose `$ref` leads to something that is no Path Item. The same holds for a path
  written beside `paths` instead of under it, and for a description without
  `paths` when the source already has bindings. The limitation names the first
  places and how to correct them. Such a pull used to report the bindings of
  those operations as gone from a complete read. The operations it can read are
  offered as before.

- **Changed:** each OpenAPI 3.2 sequence record or event is the output value itself,
  no longer inside an array of one. A record that is an array stays that array. In an
  output map, `"*"` places the members of an object record or event, and any other
  record fails the call. A non-2xx sequence that `failure` reads is still one array.
  Pull offers what `itemSchema` says as the operation's output. It keeps an output
  written for the whole sequence and reports `sequence-record-output-indeterminate`.
  The code `sequence-record-output-conflict` is gone.

- **Changed:** holding a credential no longer chooses between logins. When a target
  offers several usable alternatives that need credentials, a call that satisfies one
  now asks which to use, as it did when it satisfied several. An anonymous
  alternative is used only when nothing is configured for any other: a login held in
  part, or one that cannot be used, asks before any request. Give context `security`
  with the call to choose in advance. Under OpenAPI 3.0, 3.1 and 3.2 alike, a call also
  asks when the document of a login's scheme is not supplied, and a choice then works. It
  was refused, under 3.2 as `security-selection-required`, a code that is gone.

- **Changed:** a member map may take a part of the operation's input, as a JSONata
  expression may. A member that no slot takes is ignored, whatever its value, and
  refuses neither the binding nor the call. It is never forwarded. The code
  `input-member-unplaced` is gone. An input that is no object still refuses a
  member map, now as `input-not-object`.

- **Changed:** pull no longer calls a binding `stale` because its member map takes only a
  part of the input the operation declares. It compares the members the map takes, keeps the
  others in any proposal, and names them in an `input-members-not-taken` notice, which asks
  for nothing. A map is stale when it takes a member that the operation or the API no longer
  has, or lacks something the API requires. An input that admits undeclared members is no
  reason for `stale`, and a proposal leaves it so. An input whose members cannot be told
  apart, as with `allOf` or `dependentRequired`, is `unassessed` when it differs, and pull
  proposes no replacement.

- A member map without a slot for a required parameter or body is still refused as
  `member-map-unusable`, now with class `cannotBeSent`: the binding data is valid, and
  the request it makes cannot be sent.

- Under OpenAPI 3.2, a final 2xx sequence of other media than the binding's
  `responseMedia` ends with `openbindings.openapi.response` also when its content is
  then cut off. It ended as a failed exchange.

- Under OpenAPI 3.2, whole-query text is refused as `querystring-media-unimplemented`,
  class `notSupported`. The kind now allows it, and this adapter does not send it yet.
  It was `querystring-media-excluded`, class `excluded`.

- When a Swagger 2.0 `basePath` is not a plain path, as in an unrendered
  template, pull and invocation name it as the cause (`base-path-unusable`).
  Its operations are omitted as `invalid`, with one shared message. They used to
  be reported as needing another implementation.

- Correct Swagger 2.0 handling of the reserved `Content-Type` header. The
  adapter generates it only for a body that is present, and checks it against
  the constraints it can prove a `Content-Type` parameter places on that body.
  Pull keeps existing authored mappings for review, including when the service
  description later withdraws the parameter.

- Build OpenAPI 3.2 Accept headers from resolved Response Object keys even
  when a response media reference is broken. Pull still needs the media
  declarations to project the operation. It now retains schema constraints
  reached through Media Type Object references.

- Invocation examples now forward each value without assessing operation schemas.
  Use explicit assessment when required. Document checks, actual request construction
  and response adaptation still run.

- An OpenAPI 3.2 JSON sequence response that is cut off now gives the records
  that ended before the failure when the transport hands over the received body
  in one piece, as it already did when offered the body in pieces. It used to
  give only the failure. A record the response was cut off in gives no value.

- Read complete OpenAPI 3.2 JSON sequences as one ordered array. Pull
  projects known item constraints and preserves whole-array constraints.
- Send a JSON whole query, modeled Link values and selected first-level
  nested request encodings in 3.2. A supplied JSON query prevents
  selection of query API keys, including after an HTTP 401.

- Inspect form schemas using their effective dialect, including recognized
  cross-version declarations and both dated 3.2 dialects. A required
  interpretation the adapter cannot establish stops the affected binding.
  An ambiguous anchor no longer disables independent operations.
- OpenAPI 3.2 path parameter names can contain `?` and `#`. Their text
  cannot provide a query credential or split the request target.
- Decode zero-length typed responses. Empty text and binary data yield
  `""`, empty JSON fails, and an empty JSON text sequence in 3.2 yields
  `[]`. A 204 still has no body value. A binding can use `"output": "()"`
  to discard a readable success. Review mappings that test body presence.

- Align the SDK at `0ca70e3f` with native assessment in
  `2f53fad8b3cb9907483afe3b88fd910a32d845ba`.
  Exercise in-process native invocation and refuse unsupported transfers.
  Preserve literal author keys on pull. The three OpenAPI fixture sets
  are unchanged.

- Align the SDK at `d3c44636` with the 513-case specification corpus.
  The three OpenAPI binding-kind fixture sets are byte-identical to the previous pin.

- Pull withholds repairs that would let a subsequent pull replace an
  authored input map. A removed parameter can still leave a stable empty map.
- Whole-query forms omit null members even with an explicit media choice.
- The JSONata guest handles wrapped string split limits, replacement capture
  references and hexadecimal date offsets and widths. Unsupported date width
  maxima can now decline instead of returning an incorrect value.

- OpenAPI 3.2 whole-query forms retain their schemas and encode fields
  with the selected media types. Pull checks shared part media choices
  against both query and body declarations when either one changes.

- JSONata expressions preserve function argument identity and share the
  search position across aliases of a regex function. A transform checks
  the result of a custom copier before updating it. Concurrent uses of the
  same matcher can return `expression-declined`.

- A binding whose `input`, `output` or `failure` is a JSONata expression runs. It used to
  be refused with `adaptation-unimplemented`, a code that is gone. The evaluator is the new
  `openbindings-jsonata` crate, which the adapter brings on every target with nothing to set
  up. A string that is not an expression is `binding-data-invalid` before the call reads
  its input. `expression-failed`, `expression-limit` and `expression-declined` say why an
  expression gave no result, and never show the value it read. JSONata means what
  jsonata-js 2.2.2 does, with the kinds' departures. A number an expression copies keeps
  its exact value, and an integer binary64 cannot hold exactly fails the expression where
  it computes with, compares or writes it as text. Such a number is never rounded. The
  evaluator's README describes the limits and which expressions can be declined.
- The conformance corpora of all four editions are those of specification commit
  `9f8ed3517fee217217d5758e53319e4ff8874823`, copied whole. Swagger 2.0 had none here, and the others
  lacked 124 vectors. Each vector that does not pass is listed with its reason.
- Pull reports a binding with a JSONata expression as `unassessed` with `input-not-mapped`
  or `output-adapted`, in place of `adaptation-unimplemented`.
- Pin the SDK to `1c0016ab`. At that revision an output mismatch was marked
  on the response instead of ending the call (sdk#144).
- A header parameter or a header API key named `Cookie` is sent as supplied. Its value
  goes first in the one `Cookie` field, before any cookie pairs, and messages mask it
  whole. A required one used to exclude the operation.
- A `Content-Encoding` parameter is offered and sent. The adapter compresses text,
  JSON and form content for `gzip`, leaves it for `identity`, and refuses any other
  value. Octets the caller supplies, empty content and no content are left alone. The
  field stays with the content on a redirect to another origin.
- A parameter whose content names only `*/*` or `text/*` is read as `text/plain`.
  Such a parameter used to count as malformed. A null, array or object there refuses,
  and the message says what text takes.
- Pull says each of these in one sentence, in the new notices
  `cookie-header-placement`, `content-coding-values` and `parameter-range-reading`.
- `OpenApi::prepare_source` reads a source once and returns a `PreparedSource`,
  which answers `preflight_details` for that source's bindings. A host that judges
  many bindings no longer compares the whole description for each one (AL-240).
- A refresh proposes a changed schema that holds a keyword pull cannot carry, such
  as the OpenAPI 3.0 pattern `[^\s]+`. It proposes what a fresh pull writes and marks
  it at least `dangerous`. Every entry whose schema leaves a keyword out carries the
  `schema-not-projected` notice, a `current` one too. Such a schema used to leave
  every binding that reaches it unassessed, moved paths included. A schema pull
  cannot read, or a keyword with a value its dialect does not admit, still keeps
  what the document holds (AL-250).
- What pull writes for a schema never admits less than the source does. Where
  leaving a part out would make the keyword around it stricter, pull leaves that
  keyword out too. `not` around a pattern pull cannot write became `not` of
  nothing, which no value satisfies, and a malformed property was dropped while
  `additionalProperties: false` stayed. Both a first pull and a refresh did this.
  In a `oneOf` with several branches, one match is asked for only among those pull
  writes in full, so a document that holds such a `oneOf` is `stale` once.
- A pull adds only the schemas that its added operations and the proposals it
  offers reach. It used to add those of a proposal it then withdrew, because the
  operation is shared or a schema it reaches could not be judged (AL-241). It also
  added a schema that only a keyword it left out refers to.
- The `operation-contract-shared` message begins with what the source changed. It
  used to say only that the operation is shared (AL-242).
- A refresh keeps the schemas of an operation it cannot read. A local Path Item
  reference that does not resolve, or a Path Item or method that is not an object,
  now leaves its binding `unassessed` with `operation-description-unavailable`. It
  counted as a removed endpoint (`unmatched`, `target-absent`), so a refresh could
  remove a constraint from a schema that the operation still used. The same holds
  when a renamed path could be any of several and one of them cannot be read.
- After pull follows a renamed path parameter, later refreshes still propose new
  optional parameters and an optional body. The map used to count as the author's,
  so they were only listed in the `parameters-not-mapped` notice. The same holds
  for a hand-written map that differs from pull's only in the member names of its
  path slots. The additions change no slot or member the document has. Where the
  input already holds the name pull would use, pull adds nothing and the notice
  gives a free member name (AL-244).

- Apply the OpenAPI kind rules from specification commit
  `506211507d5b6d3441bcf2c12dc2112415cc923c`. The first request supplies required
  Accept-Encoding and Content-Length. Styled values omit null items and members
  where their serialization allows it.
- OpenAPI 3.2 sends query keys after whole-query forms, reads properties through
  applicable patterns and additional property schemas, and sends pairs with
  repeated names. An API key can accompany an input that emits the same name.
- Server expansions reject dot segments and a second leading slash on a relative
  path. Equal variable maps collapse repeated server addresses. Unequal maps
  require a base URL.
- Form bodies report one dialect refusal and use the binding's concrete part
  media type for declared ranges. The part and body budgets bound multipart
  headers. The adapter sends `text/json` through its JSON request writer.
- The adapter also uses JSON for `text/json` content parameters. OpenAPI 3.2
  reports repeated expressions and empty interior segments at the Paths key.
  A repeated server variable explains why a replacement base URL is needed.
- A whole-query form sends its members in name order, and refuses a member whose
  schemas have no type in common. A value for an API key's own query parameter
  supplies the key also when its style writes bracketed names.
- Property name patterns in an OpenAPI 3.2 form match in linear time within
  `limits.schema_fact_work`. A pattern with a lookaround or a backreference is
  not supported.

- One table holds the class, rule, place to correct and sentence of every reason
  code. A call, its preflight, the source check and pull read it, and each builds
  a refusal, a notice or a limit error through one function.
- A message says what is wrong and where, and gives at most one next step. Text
  that listed other choices, gave conditional advice or explained a rule is gone,
  with the code that searched for it. A list of names shows five and counts the
  rest. Codes, classes and remedies are unchanged but for the entries below.
- A malformed `servers` list refuses with the class `unusable` whichever level
  declares it. It had no class when the client elected the list. The message now
  names the declaration and its place.
- A binding whose `additionalMethod` is absent is reported with that method, as the
  binding wrote it, and points to `/additionalMethod`, or to `/path` when the path
  is absent. Pull named an empty method, and a call pointed to the description. With
  an absent path, `ob invoke` now finds no binding to call and exits 2, as it does for
  an absent path with a `method`. It exited 3. A Path Item that cannot be read still
  refuses and points to the description, and a `$ref` that is not a string is named.
- A `$schema` outside a resource root has the code `request-body-dialect-unusable`
  in every composition of a form schema, and pull reports it as `excluded` under
  OA31-079. In an `allOf` it was `form-body-unimplemented` and
  `implementation-unsupported`, which said that a supported dialect is not read.
- A form member whose `contentType` needs a choice has one reason in every message,
  which names the binding's `partMedia`. Pull gives it in the new notice
  `part-media-required`, on an offered or a saved binding, for each member that a
  call cannot send without a choice. Such a member no longer has
  `part-transfer-encoding` as well. A call refuses with `body-unsendable`, class
  `excluded` and the remedy `/partMedia/<member>`. In a URL-encoded or a multipart
  form, a refusal that came from the client was `request-unbuildable` with the
  remedy `/partMedia`.
- A refused `Accept-Encoding` or `Content-Length` says that only the request itself
  sets the field. A Path Item reference that leads into a cycle says so.
- A multipart member whose name or charset the kind rules out states the rule
  (OA31-082, OA31-074), and no longer asks for another implementation. A required
  body points to the description, and an optional one has no step. The row of a saved
  binding that sends an optional body the kind rules out points to the description.
- A notice on a binding that can be called gives a step only where a declared part
  needs one. These no longer carry a remedy: `callbacks-not-represented`,
  `cookie-collection-not-sendable`, `operation-id-not-used`, `parameter-bound-as-constant`,
  `parameter-credential`, `parameter-supplied-or-ignored`, `part-transfer-encoding`,
  `path-template-shared`, `response-schema-not-projected` and
  `style-member-not-sendable`. `parameter-not-sendable`, `request-body-not-sendable`,
  `request-media-excluded` and the two cookie notices keep one only where something
  can be corrected or supplied. `response-headers-not-projected` says that the
  binding's output map can add headers, where a declared one is a header it can carry.

- Request preparation borrows the binding data and shares scalar conversion and input accounting across parameter representations.

- URL-encoded forms use the client’s percent encoder. Multipart style fields reuse the checked pairs when the adapter frames the body.

- Refresh compares every saved binding one way, whether its maps are the ones
  pull writes or an author's. A refreshed input or output whose property is named
  `default`, `enum`, `const`, `example` or `examples` now brings the schema that
  property references. Refreshing an OpenAPI 3.2 additional method keeps the
  binding's `media` (OA31-024, OA32-013).

- Analysis words a declaration refusal where it finds it, so a report and a
  refusal name the same declaration. `parameter-style-unusable`, which no
  description could reach, is gone.

- Pull shares notice rendering between newly offered and saved bindings. It
  reads projection notes directly when reporting an offer.

- OpenAPI 3.2 binding validation accepts an exact `additionalMethod` token.
  Each binding requires `path` and exactly one of `method` and
  `additionalMethod` (OA32-013).

- OpenAPI 3.2 omits a QUERY with no declared request body or only excluded
  request media. Check and invocation point to the request body in the
  description. A QUERY with a usable representation requires its payload even
  when the Request Body Object is optional (OA32-012).

- OpenAPI 3.2 pull offers `additionalOperations` by their exact method tokens,
  reports excluded sequential responses, and uses the same form writer for
  part bytes and array-format examples. Refresh preserves elected media and array
  formats, and keeps the saved contract when part of its description is unreadable.

- Pull and invocation use the exact Paths key, declared query styles and form
  media choices. Pull reports discarded content keys, encoded parts, ignored
  header parameters and API keys a caller or held credential can supply.
  `input_members` exposes the names and rest slot of a binding's input map
  (OA31-026 to 035, OA31-044, OA31-059, OA31-078, OA31-084, OA31-098).
- A concrete path collision names both Paths keys and points to the parameter
  value. An unsendable input refuses before a server or credential question.
  OpenAPI 3.2 references to duplicate schema identifiers refuse only where used
  (OA31-027, OA32-010, OA32-013).
- Hosts can set JSON limits for descriptions, checked source entries and pull
  results apart from the limits on service requests and responses.

- A safe request whose connection closed before a response gets a retry remedy.
  An undispatched redirect hop reports the earlier response and retains the
  transport detail for the host (AL-144, AL-188).

- A member map whose `body: "*"` gathers an object for text or octet content
  reports the required string representation and a usable map or media repair (AL-191).

- When server variables form a dot segment or introduce a space in a path,
  the refusal names the parser's change and the contributing variables (AL-192).

- A missing method at a declared path points to the binding's `method` and
  lists the path's declared methods. An unresolved Path Item reference points
  to the description (AL-190).

- Checks repeat the notice for an optional request body that pull left out,
  including its reason and remedy (AL-218).

- Pull updates schemas in place when their held readers still use them, even
  when those readers reach several changed schemas. It allocates fresh names
  for conflicting replacements and keeps the held contracts of unassessed
  bindings. A check after applying a single entry reports any remaining
  contract changes (AL-202, AL-177).

- Pin the SDK to `24b57568`, whose source entries and check requests take the host's limits (sdk#143).

- Pin openapi-client to `e2cf02d` so YAML indentation diagnostics name the tab’s line and column (AL-130, openapi-client#116).

- Pull names an unread schema resource when it prevents judgment of a held
  request or response. Current bindings and judgments around unchecked members
  keep their assurance (AL-075).
- Pull follows schema renames in unordered combinators when another reference
  position or a unique schema comparison establishes the pair. Named schema
  entries and additions use the document's name. A combinator that
  compares the same stays current whatever its schemas are called (AL-202,
  AL-169, AL-178).
- An undefined security scheme identifies the requirement that uses it.
  Malformed header names point to their `name` member, and malformed credentials
  point to their destination origin and scheme in context. Security notices
  identify the affected alternative's own declaration (AL-063).
- Pull distinguishes excluded multipart media from selectable request media.
  A supplied body refused under a multipart or text selector names a repair
  that can send it, and a media range is offered as a binding choice (AL-191).
- Required JSON cookie refusals explain the publisher's repair while pointing
  to the invocation input. Constant values point to binding data. Undeclared
  response media refusals explain what to check when removing the selector
  (AL-193, AL-109).
- Diagnostic sentences and rendered resource remedies mask URI query values.
  Structured resource identifiers keep the query needed to supply the file.

- Pull and invocation name the missing resource for a binding into an unread
  Path Item. Pull leaves that binding unassessed, including when the path's
  template variables were renamed (AL-050).
- Pull judges other changes around a body whose selected form media requires an
  object and whose schema rules objects out. Proposals preserve the held body
  member. The finding points to `media` when a usable alternative exists, the
  optional input member when it can be omitted, or the required body declaration
  when the description needs a usable media type (AL-191).
- A non-array effective `security` is a declaration defect. A shared credential
  name points to the effective Security Requirement Object (AL-063).
- Pull uses an authored multipart part choice when checking the binding, so it
  can propose Base64 input for file parts the adapter sends as decoded bytes
  (AL-137). It omits a location map when a proposal moves its last slot (AL-205).
- Pull suggests recording a keep when it cannot judge the operation's output
  against a binding's failure map (AL-203, AL-041).
- A transport can report invalid bytes in a supported response coding. The
  diagnostic points to the service's encoded content (AL-189).
- Projection notices and comparison statuses identify unchecked schema constraints.
  The wildcard JSON disclosure reports the choice without a repair hint
  (AL-063, AL-087).

- An unmapped final non-2xx points to the service's response. A 401 after a
  redirect dropped credentials points to the redirect. A Bearer
  `insufficient_scope` 403 after sending a credential points to its context
  member (OA31-115, OA31-117).
- The public `bearer_challenge_has_error` helper matches errors in Bearer
  challenges, including quoted-pairs in field values.
- Pin openapi-client to `d278bbd5` so native callers can use `SendProgress` to tell whether a cancelled request could have been sent (AL-116, openapi-client#115).
- Refusals name the deciding condition and the action a host can take. Source check data, pull details, challenge schemas and invocation diagnostics expose the remedy as a kind and target. Proved malformed encoding and server declarations are ruled omissions (adoption-loop bar B5).
- Refusals name the deciding condition and the action a host can take. Source check data, pull details and invocation diagnostics expose the remedy as a kind and target. Challenge schemas name the required context members. Proved malformed encoding and server declarations are ruled omissions. Duplicate-name diagnostics stay within the configured input budgets (adoption-loop bar B5).

- Empty required styled query objects show an example value. An optional schema-style cookie refusal names the input member that can be left out. A range-only multipart omission ends with its rule (AL-135, AL-193, AL-137).

- Malformed JSON response diagnostics expose the parser's line and byte column (AL-145).

- Pull reports rename candidates when only schema annotations differ. It links omitted candidates to their omission entries (AL-044).

- New operations use the schema names established by existing bindings even when a nested schema file was not supplied. An unchanged same-named schema stays current when a union's branches move into named schemas (AL-169, AL-178, AL-202).

- Form diagnostics identify empty type sets, invalid type names, unresolved references and dialect declarations. A proved form defect, including a misplaced `$schema`, leaves the source inventory exhaustive (AL-063).

- Pull excludes server declarations with a missing variable, an invalid template or variable declaration, an unusable query or fragment, or fixed URL text that cannot be sent. It names the rule and the publisher's correction. An authored binding can use an explicit `server.baseUrl`, which its refusal names when callers can set one (AL-192).

- Pull relaxes schema constraints that an unresolved reference would make stricter, including `unevaluatedProperties` and `unevaluatedItems` when annotations may be missing. It keeps exclusivity among known `oneOf` branches and negation of known branches in a plain `anyOf`. Reference reachability is settled once per schema for each kind of check, and pull still reports the missing reference (AL-075).

- Pull offers a multipart body when its optional range-only parts can be left out and another part can be sent. The notice names the member that needs a `partMedia` choice. An optional range-only part no longer masks another member's refusal (AL-137).

- Pin the SDK to `46d3775f` so an added pull entry's notices are admitted and read (sdk#141).

- Pin openapi-client to `b4ea6ecb` for the native incomplete-body detail and YAML control character locations (openapi-client#113). A call reports when the connection closed before the whole body arrived.

- A pull adding a binding to a deprecated operation gives the source deprecation notice on the added entry.

- Pull offers a server template whose defaults cannot be sent when admitted variable values produce a sendable URL. The refusal names the context variables that replace the defaults. A default with a query or fragment still makes the server unusable (OA31-090).

- Malformed boolean declarations identify the value read for path parameters, form encodings, and multipart headers.

- Kind descriptions show input and output member maps with a constant query value and a response header.

- A host-like relative server URL names `server.baseUrl` when callers can set another base.

- When a proposal removes a schema keyword named `nullable`, the comparison says that JSON Schema has no such keyword.

- A refusal for a delimiter in caller data names the character and where it is (OA31-067).

- A response media type missing from the description for that status has its own reason,
  `response-media-undeclared`.

- Required content parameters report why they cannot be sent. A server URL with
  a query or fragment after default substitution cites OA31-090. Form refusals distinguish
  excluded multipart media and referenced part headers from malformed declarations.

- Server refusals omit userinfo and identify missing variables and braces in defaults.
  Required parameters and host limits report the refusal class of their cause.
  A form writer reports the style or media failure at the field that stopped it.

- Host refusal classes identify the cause of an unsendable parameter, form or request.
  A body needing a media choice gives `cannotBeSent`; a binding selecting no matching
  declared media gives `unusable` (OA31-033, OA31-132).

- Pull excludes malformed parameter content declarations under OA31-023. When no effective server can be used, the omission names the servers and their causes.

- A JSON cookie refusal explains a quotation mark it cannot carry. A query style refusal identifies the input and the condition that failed.

- Pull discloses nested members an object style cannot write and collection values a schema-style cookie cannot send (OA31-059, OA31-072).

- Missing schema resources on added and existing bindings share the `referenced-resource-missing` code.

- An empty response labelled with a content coding is read like any other empty response,
  including when the binding maps a failure status (OA31-119, OA31-120).

- Pin openapi-client to `3b6da262` so an optional OpenAPI 3.x parameter with neither `schema` nor
  `content` can be inspected and omitted when preparing a request (openapi-client#112).

- Pin openapi-client to `1e578948` for opt-in native gzip decoding and the connection-closure detail (openapi-client#111).

- Pin the SDK to `82fac725` for branch evidence within the shared problem budget on failed anyOf and oneOf unions (sdk#140).

- Pull keeps the operation and discloses an omitted optional parameter that declares neither
  `schema` nor `content`. Supplying it refuses the call with class `cannotBeSent` (OA31-023).

- OpenAPI invocation diagnostics and refusals expose fixed words and UTF-8 value ranges for host masking (panel 11 row 9).

- The range-only multipart exclusion says that a binding's `partMedia` must name a concrete type (OA31-078).

- A non-ASCII text body refusal names a UTF-8 binding `media` when the selected declaration accepts it (OA31-074).

- A refused JSONata input or output expression describes what a member map in that position can express (OA31-043, OA31-045).

- When a 3.0 Operation Object holds `$ref` and lacks `responses`, the exclusion names the ignored member and its value in one sentence (OA30-009).

- Pull bounds reference layout rebuilds, skips Operation Objects used as reference targets, and keeps independent operations when inferred layouts reach the client limit (OA31-020).

- OpenAPI 3.1 Base64 form inputs respect null exclusions in authored `enum`, `const`, and `not` assertions, including on array items.

- A response missing a selected charset names the shorter `responseMedia` to set. An unreadable text charset names OA31-121. Matching parameters stay in the selector (OA31-105).

- Value refusals for invalid Base64 and JSON cookie representations report `cannotBeSent`. Nested styled values and an array under deepObject report `excluded` (OA31-132).

- Style and form member notices give the affected operation input at `details.inputPointer`, following the binding’s member map (AL-140).

- Pull lists current renamed schemas under their document names. Rename candidates prefer matches in method and path shape, and the report names tied alternatives together.

- Pull lists relative schema files when the source has only a private base. An OpenAPI 3.0 operation missing responses names an authored Operation Object `$ref` and its target.

- Pull omits JSON content cookies whose schemas require a quoted string or an object member. A required one excludes its operation (OA31-072).

- Pull checks the output under a binding’s selected success media. When the service changes a declared media parameter, the refusal names a selector that accepts the response (OA31-105).

- Count JSON values in response content without counting object names. A refused response names the maximum number of values (AL-119).

- OpenAPI 3.1 Base64 form inputs keep an admitted null member or item (OA31-079, OA31-080).

- In the entry document and supplied resources, a local protocol reference gives an untyped object its use site’s kind. Pull names the reference when a parameter target is missing or malformed (OA31-020, OA31-023).

- Pull leaves out operations whose required parameter or form body has no sendable styled value. It names the member and checks alternative request media. A required parameter still needs a defined value when its array schema admits null (OA31-059, OA31-061).

- Propose removing an existing `responseMedia` that matches a success media type
  when a fresh pull omits the selector because their outputs agree. The match
  includes selectors that omit declared parameters (panel 9 row 12(a), AL-109). A keep records a deliberate narrowing.

- Follow the declared OpenAPI 3.1 edition for form strings with `format: binary`
  (AL-057). In 3.1.0 and 3.1.1 pull projects Base64, multipart sends decoded
  bytes with filename `blob`, and URL-encoded fields send the Base64 text.
  The default in 3.1.2 remains text. Pull gives the legacy binary note only
  when the annotated string or array item takes the text default.

- Pin openapi-client to `add4b6be` for its exact parser with `serde_json` 1.0.157 (openapi-client#110).

- Require `serde_json` 1.0.157 or later in the 1.x line, and lock it there, for
  RUSTSEC-2026-0649 and RUSTSEC-2026-0650. The packages accepted 1.0.151.

- Pull uses the native request's `body` member to repair a multipart choice when the binding has no input map.

- A nested header value refusal uses the declared header spelling in its remedy (panel 9 row 13b).

- Preparing another target keeps the same source graph available to concurrent calls and preserves a completed inventory.

- When only the default response supplies the output, pull also names 204 and 205 responses that declare content (panel 9 row 13c).

- The loopback server notice recommends a caller base URL only when the host permits one (panel 9 row 6).

- An empty multipart refusal gives a remedy for the binding's constant, residual input or named body member (OA31-082).

- Pull keeps the declared schema of a required styled slot and explains why a non-empty value cannot be sent. A deepObject notice names the required nested member.

- A resolved form schema keeps the required styled members from every contributing root.

- Pull compares moved bindings with authored maps within a separate scratch budget and skips unrelated plain object inputs before copying their schemas.

- A response media mismatch distinguishes a declared alternative with a shared output, a different output, and media undeclared for the returned status (panel 9 row 12b, AL-109).

- When only the default response supplies the output, pull names the declared success statuses with no content (panel 9 row 13c).

- A parameter refusal names the nested member to leave out when the operation's input allows it (panel 9 row 13b, AL-135).

- Pull explains when a sole wildcard success media selects JSON for the output and Accept (panel 9 row 13a, AL-087).

- Pull and check name the sole effective loopback server when the description's recorded location has a non-loopback host (panel 9 row 6).

- Pull reports undefined Responses Object keys as notes (OA31-023).
  An operation with a defined response stays available. If no defined response
  key remains, the report excludes that target and the pull stays exhaustive.

- Cold invocation and preflight prepare the bound operation. Pull and source checks still prepare the complete inventory and share the admitted graph (AL-155).

- Pull reports each Path Item blocked by a missing file and keeps a relative resource name when the entry has no location (AL-050).

- Pull compares candidate route renames through authored member maps and established schema names. An alias keeps the matched map (AL-044).

- New operations and schemas refer to the document's schema name when existing binding references identify it unambiguously.

- Pull carries a multipart choice to a unique renamed part whose declaration accepts the choice and projects the same property under the selected media (AL-137).

- A form style refusal names the nested member or array item and its value type (AL-063).

- Pull discloses nested style values it cannot send, narrows deepObject inputs and omits optional slots with no sendable non-empty value (AL-066).

- Invocation refuses a supplied multipart body that produces no parts before transport (OA31-082).

- Pull judges a text body as a string when its schema excludes strings and explains the media type's input (AL-041).

- A binding can omit declared media parameters from `responseMedia`. Pull keeps
  the authored selection and judges its output. A parameter-only response mismatch
  names the shorter selection that accepts it (panel 8 row 13, OA31-105).

- Pull can judge a shared schema when its reference remains a whole branch
  of a combinator and an author inlines another branch (panel 8).

- Pull omits `responseMedia` when several success media project the same schema
  and read the content alike (panel 8 row 12, AL-109).

- Pull replaces dots with underscores in operation keys derived from paths. A dot
  in a unique operationId is preserved (panel 8 row 14).

- Pin openapi-client to `1ad3df18` and the SDK to `d5d6d1ca`. The client
  refuses multipart requests with no parts and ignores undefined Responses keys.
  It preserves non-OAuth scope lists and distinguishes empty input
  from YAML syntax errors. The SDK retains a bounded prefix of each failing
  anyOf or oneOf branch's problems in schema explanations.

- OpenAPI 3.0 operations with nonempty bearer and API key scope lists now pull
  and can use their declared security alternatives, including root security and
  anonymous access (OA30-023).

- Pull judges each binding's body under its selected request media. Applying the
  proposal writes the input for that representation and keeps the binding's
  media spelling and authored body member name (OA31-033).

- Pull names success media choices, constant parameters, malformed media keys,
  conflicting paths and unavailable security alternatives. OA31-023 document
  defects have stable explanations and declaration pointers.
- Pull explains unresolved references under `definitions` and a changed `$id`
  base. Missing files appear on existing bindings and in the inventory.
- Rename `deep-object-array-unusable` to `deep-object-shape-unusable` for required
  deepObject parameters whose schemas admit no object. Pull omits unsendable
  optional query and form members, including array-or-string unions.
- Optional parameter disclosures belong to their binding. A success media selector
  with no match leaves the binding stale with a repair proposal and the
  `openbindings.openapi.response-media-unmatched` notice. Removing a former
  success body proposes removal of the output as a breaking change.
- Pull preserves a compatible authored multipart choice on an unambiguous member
  rename and projects range-only parts with an authored choice.
- Redirect diagnostics identify the stopped destination and cause. Successful
  responses with malformed JSON or unexpected media carry typed reasons. API key
  prompts name the field, and refusals keep declared header case.
- Credential challenges resolve relative OAuth authorization, token and refresh URLs
  and OpenID Connect discovery URLs against the elected API server, including
  `server.baseUrl`. This changes `tokenUrl`, which previously used the description's
  retrieval URI. Server election precedes credential discovery.
- Source preparation avoids reparsing embedded JSON for its cache key and builds
  the concrete path index on the first templated expansion.

- Both OpenAPI kinds accept a binding's `partMedia` choices for multipart members
  that declare a media list or range. Pull writes the first concrete choice and
  discloses the alternatives (panel 7 row 8, AL-137).
- Optional `Accept-Encoding` and `Content-Length` parameters can be omitted. The
  adapter refuses supplied values and pull leaves the parameters out of the
  operation input (panel 7 row 10, AL-020, OA31-104).

- Pull lists the declared parameters an authored member map leaves out in one notice
  per binding (panel 7 row 6, AL-041).
- Pull explains why `Set-Cookie` from a success response never reaches output and
  whether the description supplies a cookie API key for context (panel 7 row 9).
- Pull reports separately when the `default` response supplies the whole output or
  contributes alongside declared 2xx responses (AL-112).
- Style parameter refusals explain empty objects and name nested object members that
  cannot be serialized (OA31-059, OA31-061).
- Invocation diagnostics distinguish DNS failure, connection refusal and TLS
  establishment failure when the client identifies the cause.

- Pull writes `responseMedia` for a single concrete success representation. Existing
  bindings get a proposal adding it. Exact 2xx and `2XX` media take precedence over
  `default`. A matching `default` schema can still contribute to the output. A media
  mismatch names the received and selected types (AL-109).

- Pull projects JSON and string-compatible text content parameter schemas, restricts
  untyped form bodies to objects, and discloses array parameters that cannot use
  `deepObject`. The OpenAPI 3.1 raw binary form warning gives the full migration
  spelling. A pull notice names output map fields the response view always omits.
- Pull keeps caller input names across matched route moves, describes schema changes
  with the author's carried annotations in place, and identifies the source holding a conflicting
  binding key. A YAML merge-key refusal gives the count and the first location.
- The OA31-098 reason code is now `security-alternative-unusable`. A challenge
  explains a named alternative's defect. Hosts can use `OpenApiDiagnostic::client_message` for a client cause
  with observed and maximum limits.

- OpenAPI 3.0 now matches a binding's request `media` against `type/*+suffix`
  keys. An exact subtype wins first, then a matching suffix, then `type/*`,
  then `*/*` (OA30-003, OA31-033, AL-114).

- Pull reports a notice on each existing binding whose source operation is
  marked deprecated. The author keeps control of deprecation on the operation
  and binding (AL-074).

- Pull reports `judgedPartsCurrent: true` on an unassessed binding when
  only parts it cannot judge remain uncertain (AL-041).

- The adapter uses SDK `7e14e2e8`. Read a failed call's local reason from
  `InvocationControl::diagnostic()`. `OpenApiDiagnostic` carries the sentence,
  refusal class, limit, client cause and bounded response facts when known.
  It replaces `OpenApi::pre_request` and `Transport::diagnose`. Input-independent
  checks use `OpenApi::preflight_details` and its `Preflight` result.

- Pull proposes moving an authored slot when one parameter of the same name
  moves location on its target and the binding remains usable (AL-068).

- Pull excludes a required form body whose schema admits no object (OA31-073,
  AL-076). An optional body can be left out and another usable media key can be chosen.

- OpenAPI 3.1 request schemas keep `readOnly` properties as optional members.
  OpenAPI 3.0 request schemas omit them (AL-077).

- Pull writes a schema's `example` as a member of `examples` in JSON Schema
  2020-12, including nested and referenced schemas (AL-073).

- Pull selects JSON for a sole `*/*` or `application/*` success key when its
  schema declares a non-string JSON type (AL-087).

- OpenAPI 3.0 bindings can select final success content with `responseMedia`.
  Pull elects a concrete representation for multi-media successes under both kinds
  (OA30-003, OA31-105, AL-087).

- Pull resolves a relative `$id` and references naming it in an embedded OpenAPI
  3.1 description without `location` (OA31-011, AL-025). An unmatched relative
  schema reference is reported at its source pointer.
- The adapter uses SDK `20101806`. Use `CanActOnKind::can_act_on` to ask whether
  an `OpenApi` provider can invoke a binding of a kind. Its source check returns
  `CheckResult::Checked(SourceEntry)` on success.
- Hosts can use `Options.direct_loopback = DirectLoopback::Every` to allow bearer
  authentication over HTTP wherever they guarantee a direct loopback route on every hop.
  Use `DirectLoopback::Origins` for the per-origin guarantee formerly set through
  `Options.direct_loopback_origins`. The default requires HTTPS for bearer authentication.
- Pin openapi-client to `dd015b5` for structured-suffix request media keys
  (openapi-client#104) and `Content-Length: 0` on empty native request bodies
  (openapi-client#103).
- The native reqwest client resolves `localhost` only to loopback addresses
  for direct connections (openapi-client#102).

### Changed

- Breaking change to pulled OpenAPI 3.0 and 3.1 inputs (panel 10, rows 1 and 2).
  When regenerating a document pulled before this change, callers must pass the
  request content in `payload` (previously `body`). Pull writes `"body": "payload"`
  and qualifies a parameter named `payload` by location. An existing
  `"body": "body"` map is kept and judged as authored.

- Pin the SDK to `10ac6642` for its `serde_json` 1.0.157 lockfile update (sdk#139).

- For an unmatched target, pull lists new bindings with the same input and output
  in `details.renameCandidates`. Adding a candidate's operation key as an alias
  lets pull reuse the existing operation (item 66 C, AL-044).
- Pull follows an `operationId` to a new path or method when its generated binding
  key identifies the existing binding. The proposal includes any input and output
  changes and their effect on callers (item 66 A, AL-016).
- Pull follows a renamed path template parameter and proposes a member map that
  keeps the caller's input names, including across a swap (item 66 A, AL-058).

- OpenAPI 3.1 multipart members and array items with the identity coding `7bit`,
  `8bit` or `binary` take canonical Base64. Both encoding branches send the decoded bytes (OA31-084).

- OpenAPI 3.1 bindings can select final success content with `responseMedia`.
  Pull selects a concrete representation for multi-media outputs. Invocation
  advertises that type plus mapped failure media and checks the returned content.

- OpenAPI 3.1 request media selection matches structured suffix keys between
  exact subtypes and type wildcards when the binding specifies a media type.

- Form fields carry canonical Base64 text in URL-encoded requests. Multipart
  fields carry the decoded bytes. Form projection reads composed member types
  and preserves nullable binary fields.
- Pull includes `default` when it can cover a successful status, translates
  legacy pattern escapes, and reports the location of omitted constraints.
  Schema proposals identify nested differences and mark an incompatible
  directional comparison as breaking. An unchecked request schema names the
  bundling remedy when the description needs an external file. Losses and omissions
  list their missing files in `details.inventory.requiredResources`.
- Pull names its request media choice, unusable response keys, array cookies
  and host-like relative server URLs. Credential challenges follow document
  order and include the scheme description. OAuth and OpenID Connect annotations
  also carry HTTP endpoints on loopback hosts. Basic prompts mark only the
  password as `writeOnly`.
- Hosts can use `OpenApi::preflight_details` to inspect an input-independent
  refusal. A stopped redirect's diagnostic explains its cause, and
  `ResponseDiagnostics::redirect_origin` gives its destination origin when known.

- Pin the SDK to `c0256ae`, which applies the schema-comparison profile's structural
  identity rule for guarded reference cycles and normalizes a shared reference to a
  self-contained recursive schema once instead of once per path.
- Pull reports `only-unjudged-members` when a current binding's whole output names the
  same unresolved external schema as its single `200 application/json` response.
  The report names the reference and still blocks pruning.
