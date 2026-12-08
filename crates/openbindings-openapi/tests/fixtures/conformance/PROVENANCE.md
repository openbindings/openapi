# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `3c0330acf05933628810e3e6c99f1f19c986a0e5` (spec#217).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `4b49ed2a009eea6e3521b5c88ef06a2d6c6c3fbfc6acff88dd7ef834c6b20169` |
| `format.json` | `4e6a9ec29938936d80284ec96cb11a52582422310cb6cbed1c6d30075c3ebf18` |
| `requests.json` | `2ee33b0cc53da610f83e169d5a7043f46c923a7ff7991b0d9ffd024c3dc381d5` |
| `responses.json` | `e3794e36242fd410a7455df2f187e5ebd3400f6553b9c02f7e160b1b7d25e9c0` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
