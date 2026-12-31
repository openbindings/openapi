# Independent OpenAPI authoring consumer

From the repository root, run
`cargo run --locked -p openapi-authoring-consumer --example author`.
The [example](examples/author.rs) starts with an embedded OpenAPI 3.1
description and prints the authored interface for `GET /items`.

`src/lib.rs` uses the public SDK packages to check a proposed source, read what it offers
through a pull, select a target, author an OBI, validate it and reload it. Tests
independently create a binding and prove direct and referenced mounted-target
correspondence using the public OpenAPI client. The author owns the operation, source and
binding keys; an unknown schema dialect and exact numeric data survive. Sources use
`KIND_31` with a `document` embedded as a JSON object or as JSON text, and an optional
`location`. The tests author from both carriers, and the OBI keeps the carrier it was
given; the object's own text is the description the client reads. A supplied resource
recovers a target mounted by a reference relative to the `location`. Binding data uses
`path`, lowercase `method` and, as a pull offers it, a member map for the operation's
natural input; the consumer selects a target by its operation pointer in the source and
authors the binding data the pull offers for it, keeping none of the pull's additions. `examples/author.rs` authors from an embedded object.

Run `python3 tools/verify-openapi-authoring.py --wasm` from the repository root.
For extracted packages, add `--archives --sdk-source <cached-sdk-checkout>` at the
pinned SDK revision. Source mode resolves SDK dependencies through pinned Git sources.
`openbindings-internal-json` is used solely for qualification owner counters;
consumer behavior uses public SDK APIs. The small Wasm export is test plumbing; its Node
probe pulls and authors from both carriers, building the embedded one as text so its
exact number never becomes a JavaScript Number.
`examples/measure.rs` is preserved as a stopped measurement example, compiled but
never executed by qualification or CI.
