# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `67cc1732c834a5aaf6ca1f79ad6898cf0af5c358` (branch `feat/openapi-kind`, 2026-11-22:
the final polish of the candidate's third revision, whose rule numbers differ from those
of `2e1e696`, with rulings R3-1, R3-2 and R3-4 applied). The corpus is informative: where it and the defining document differ, the
document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `c30e6d9fb47d403130c7129042b09c921bb5a64df0b67626ca5985fcefe54f28` |
| `format.json` | `67ac28cb37690b019df4801af0e1da5c913d94aed3fc673c38fabf6a279a4290` |
| `requests.json` | `6fa82806667f2c8e2871eca36757b612ec89050310bc745208eb509349a264a8` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
