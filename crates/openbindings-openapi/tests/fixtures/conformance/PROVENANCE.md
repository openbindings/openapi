# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository,
branch `adopt4/kind-rulings`, commit `2bd90b5a1a0d625fc6e86dd0472c8debda1cb37b` (spec#205 head before merge).
The pin moves to the squash commit after the merge.
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `8559e175176490ef7bff74093b31be8ab985c761977eb6872142196b263ae282` |
| `format.json` | `298b8d5d6acd10109c66dcd1a411c6d93c24fa37737e06afadac5002b38b0a18` |
| `requests.json` | `73518493c7779b80bff2af63255218b75d7c81115e6798a2833a9323de7846f6` |
| `responses.json` | `9cef86bce9f45aaaf023e8c954445e3cbd06a99c3ce5877378bc386b03c12f5d` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
