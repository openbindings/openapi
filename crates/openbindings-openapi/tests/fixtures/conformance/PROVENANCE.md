# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `3cb2f43ea9dd7a6499155a81b6049deabcb5566a` (branch `feat/openapi-kind`, 2026-11-23:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2 and R3-4 to R3-13 applied; R3-7 added Q288 to Q292, R3-10 added Q293 and
Q294, R3-11 added Q295, R3-12 added Q296, Q297 pins OA31-085's items under R3-12, and R3-13
added Q298). The
corpus is informative: where it and the defining document differ, the document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `4b156a30c47f6d25e7663195452b683f6093f06f45ac2a95aa87e8d0c9023feb` |
| `format.json` | `a0f37535ca883007197879994e545f5a5cd9c217ce3d578885c3befe2a239959` |
| `requests.json` | `85bc941ec718c555a964aeb014b787f9d6698b5558b4c0f2355252b9345f2b63` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
