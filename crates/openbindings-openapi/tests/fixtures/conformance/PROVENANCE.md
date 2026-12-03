# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `58b009c6503543e6e9529aa64a9f9580d684046a` (spec#204).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `76a75a584bbe2b05e37cce0465a79f9d10f624a4d0737b75683abaf0088cb6f1` |
| `format.json` | `e0f11b284b2f10529636269cced2da746369e967e0a719461643e6d08022452e` |
| `requests.json` | `8a9293a75616ecb9dc6c5873a492422f018d70aae3f07d18ec5cf987264d83b4` |
| `responses.json` | `8011ae3102d5528db02d0724244a2acad20f307625af19ffb78beb05ee0e5ce0` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
