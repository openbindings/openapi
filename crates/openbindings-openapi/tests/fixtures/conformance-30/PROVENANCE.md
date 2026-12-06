# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `04bfa4e9f45e7a9c0220a9cf7fedcd240ca91315` (spec#210).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

The 3.0 corpus is a delta. The 3.1 corpus exercises the incorporated rules.

| File | SHA-256 |
| --- | --- |
| `README.md` | `77e662c778181729c0c0b791f780a12f809cd6ea05c8aa29bdfb6f164885651a` |
| `format.json` | `17425a621216a37780aaea6f115e3bf148372bcf09ce4065b64ca121310e6b37` |
| `requests.json` | `21fb63c8cc1649871ab58b159c4b726aa69177d925947931f20b6dc7c2dccc78` |
| `responses.json` | `5f65e4774c1de9ee5c709587f73fcdd9238044cbe1480102aa54031ea7047a1c` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
