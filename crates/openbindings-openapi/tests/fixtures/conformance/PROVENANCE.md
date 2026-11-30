# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `737dc334277365cc887d92769c6f59fea3e70d2f` (branch `feat/openapi-kind`, 2026-11-23:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2 and R3-4 to R3-13 applied; R3-7 added Q288 to Q292, R3-10 added Q293 and
Q294, R3-11 added Q295, R3-12 added Q296, Q297 pins OA31-085's items under R3-12, R3-13
added Q298, and Q299 and Q300 pin the job 14 review's two readings: an array value takes
its coding from `items` alone, and a form body OA31-079 makes unusable refuses every call
that sends content). The
corpus is informative: where it and the defining document differ, the document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `eef3b75942951d4e2386e50ce684e661d973ce21903de1bea263d112f16e7bb6` |
| `format.json` | `3d2789cfd33ea53a3b7c8bbf7ff3d53ba19042e21a957512f88c73c8d31deca7` |
| `requests.json` | `a5cc2e9bcdec62661d8a63dcdef171093dec9ddf60a6ad66ae553cf010ec8d85` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
