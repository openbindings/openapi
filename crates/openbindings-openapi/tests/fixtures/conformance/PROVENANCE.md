# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `4ddf8ba80ed7519654ad6cdc608fa7de4ca1a03a` (branch `feat/openapi-kind`, 2026-11-23:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2 and R3-4 to R3-11 applied; R3-7 added Q288 to Q292, R3-10 added Q293 and
Q294, and R3-11 added Q295). The
corpus is informative: where it and the defining document differ, the document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `9fb90cb68f8cfe13c414e61c115a5b317fb098213c027d984e549ef835f2411a` |
| `format.json` | `cbff4eb42aaaaf07ab94862a639e55349d8605736f904569f8d2bf25d46b64c1` |
| `requests.json` | `b9405d77d857149ea07d5afa1cf41d0c831af6e2c6efe6969d6ae917e7520adf` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
