# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `e53e557ef79cc05f545862cb5af36b3019800c2f` (spec#216).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `dbbbdf01d2d81cd7281eea6206d6953564ec7a42e64bd4d7e81af9c534a07408` |
| `format.json` | `c71f2fd6d613c87dba83be20761eb150c940b1ad080af8022bb265e6af6b3605` |
| `requests.json` | `c6de4dcb1c953fdfc71471429504c24f4302b62b0602bb478a465c924326d3e5` |
| `responses.json` | `e3794e36242fd410a7455df2f187e5ebd3400f6553b9c02f7e160b1b7d25e9c0` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
