# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `fc713c5474dda7bd2bd709a6511a6720b1025b32` (branch `feat/openapi-kind`, 2026-11-22,
the final polish of the candidate's third revision; its rule numbers differ from those of
`2e1e696`). The corpus is informative: where it and the defining document differ, the
document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `6c8faffa1b4a75e3e7a64bc6b30f9fd35adce69652022e90639ec612baafbbb0` |
| `format.json` | `7006467278d5d67e88d9eb4ab8f57457c416880914a10bfec7db39010e7bc777` |
| `requests.json` | `6fa82806667f2c8e2871eca36757b612ec89050310bc745208eb509349a264a8` |
| `responses.json` | `85454223eae19529f072edf5851451ae7d80deb8ed712da741cf566cb936fb69` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
