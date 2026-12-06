# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `1028960aae65afb54ea92b6800c7a18738253181` (spec#212).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

The 3.0 corpus is a delta. The 3.1 corpus exercises the incorporated rules.

| File | SHA-256 |
| --- | --- |
| `README.md` | `86793b21107e0a52d57bd9f0b30c0971d42c1674761481526efd3b89767bfd57` |
| `format.json` | `c86e0b13695e8d203d3f8563813b10b1292b9e266952a8c9862d93f2a8bcc037` |
| `requests.json` | `190ea082bd27398aba700169783927150854784461331fd6d55b72e62773c336` |
| `responses.json` | `12d92129cd31410177f53181854f12036982ef3cbdd7ab926d497957a9a40094` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
