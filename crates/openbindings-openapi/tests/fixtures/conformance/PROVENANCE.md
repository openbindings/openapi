# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `1028960aae65afb54ea92b6800c7a18738253181` (spec#212).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `cc8d35bdb1bda8945fd087570685788dd02b32c6594691a7167652b33cd853e4` |
| `format.json` | `0901efd774214790f53c978ed2bb2a5b4387a7d5d3b369dfaa827c754007b3e6` |
| `requests.json` | `2959c626509cd6fa934a062f2bb3853e62a11c44dbddb8f49a7b732391d71567` |
| `responses.json` | `e3794e36242fd410a7455df2f187e5ebd3400f6553b9c02f7e160b1b7d25e9c0` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
