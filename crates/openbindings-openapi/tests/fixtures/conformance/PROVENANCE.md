# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `04bfa4e9f45e7a9c0220a9cf7fedcd240ca91315` (spec#210).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `6d409031140d273f7f454b3665954f50d4f7a4606e7d32fc3aeb37b004de42c1` |
| `format.json` | `f446ad8f49c099298c8d478ce90fe1d8177a6fdc843953726aa895288c16b9cc` |
| `requests.json` | `8c5577772f79369c5f59834b9125bcf68b9e7748544a136ca8a683f23a721e9d` |
| `responses.json` | `9cef86bce9f45aaaf023e8c954445e3cbd06a99c3ce5877378bc386b03c12f5d` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
