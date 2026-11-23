# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `34ce347015c51269eb9e0086f5ee6d9d239faab3` (branch `feat/openapi-kind`, 2026-11-23:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2 and R3-4 to R3-12 applied; R3-7 added Q288 to Q292, R3-10 added Q293 and
Q294, R3-11 added Q295, R3-12 added Q296, and Q297 pins OA31-085's items under R3-12). The
corpus is informative: where it and the defining document differ, the document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `8ce87ba3a8e78438bf2e70ca8a52cbd9cc6d2a77f7754f4c845ae9ee6ccccd0a` |
| `format.json` | `69ec36bb39446438c84ea4ffb2feec09638b0c4b5972f944023f1ff792d6debc` |
| `requests.json` | `a131e95dda3e411b748f9c2213f66c2e0a52f768e093bfc59381eca763d6418b` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
