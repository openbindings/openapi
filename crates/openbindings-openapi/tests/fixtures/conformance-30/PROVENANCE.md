# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `a2ef6d226e105e532bcdb31b365aa88f511f9c6d` (spec#206).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

The 3.0 corpus is a delta. The 3.1 corpus exercises the incorporated rules.

| File | SHA-256 |
| --- | --- |
| `README.md` | `9453b3baea7379559edb92cc06ca5033fa6959736f252122eb35fc9a991b91b2` |
| `format.json` | `04893c0eb3be9ba66ef534a2f542bce77beac7a53012088eb157d18a2e6cccf6` |
| `requests.json` | `237dd04471284daabbc0952512f2155ce03615246ed371d9b061d09016ce3041` |
| `responses.json` | `5f65e4774c1de9ee5c709587f73fcdd9238044cbe1480102aa54031ea7047a1c` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
