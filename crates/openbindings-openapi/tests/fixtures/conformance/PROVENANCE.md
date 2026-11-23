# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `5cc9f675d148a3787e06d40f8928db45d4b77478` (branch `feat/openapi-kind`, 2026-11-22:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2, R3-4 and R3-5 applied; copied again on 2026-11-22 from the same commit, unchanged). The corpus is informative: where it and the defining document differ, the
document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `bf647f663333378608e77de5642eb2d4fce29b864cfa02c1ce28d8bb1f7f7c1e` |
| `format.json` | `5e65a0d193606588994fa379ddf34f8dd5255ade32d5f4529671eb29789a86ff` |
| `requests.json` | `a5a3b33d22bdd72ef42d251a5630833081a5a7731d21d27498090f187232bd31` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
