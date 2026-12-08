# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `b1056b395365d6a663e65452f77f2e85ac6b6b7f` (spec#218).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

The 3.0 corpus is a delta. The 3.1 corpus exercises the incorporated rules.

| File | SHA-256 |
| --- | --- |
| `README.md` | `9a1a9a1b2a90b412257418dc7716e43d6a076c1a819ae5e841c753848d033f2c` |
| `format.json` | `285e9998ea1db50c168bd64cafc9b38948844ecdfff03fdd4e48e9e3a2e6700e` |
| `requests.json` | `c6537e650735b4d9dac9e9fb4f82cdf4cfe08fca39e5fac4ad3573102e63d73b` |
| `responses.json` | `12d92129cd31410177f53181854f12036982ef3cbdd7ab926d497957a9a40094` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
