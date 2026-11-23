# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `36712a7eb4896e3817c3429d7cb1730b8e4bb452` (branch `feat/openapi-kind`, 2026-11-23:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2 and R3-4 to R3-12 applied; R3-7 added Q288 to Q292, R3-10 added Q293 and
Q294, R3-11 added Q295, and R3-12 added Q296). The
corpus is informative: where it and the defining document differ, the document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `c5f8a1aa042adb7b8b047d6be21808288b490ce04313f89e1598867f080b9980` |
| `format.json` | `2c27bb72c88d5a6e32d571b0173a1abe4ef35c813522838702de1ef19a2211ef` |
| `requests.json` | `aabfe90857f3c28162934d4cc4210fd4f62b79079f085e3f8f01b2389a0a431f` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
