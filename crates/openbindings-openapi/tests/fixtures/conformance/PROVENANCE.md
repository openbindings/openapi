# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `2e1e696e762129b81940f6da2d12b9dc53e5f28e` (branch `feat/openapi-kind`, 2026-11-22,
the third revision of the candidate text). The corpus is informative: where it and the
defining document differ, the document governs. Its README's links are relative to its own
folder in the specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `7def7c7e91e89aa9cbd9413613b63d5f81e80c260ab80e7765f01774047e296b` |
| `format.json` | `1ffe62cc374d0dadd884d86d11a586340f37ee9f2d89f2cb550ebbe63572ef6e` |
| `requests.json` | `ce9131543b8129de88f37290a8feb2e1aec43f6463b7c9af9fc7ab75b163b931` |
| `responses.json` | `1529d6ea864d07baa30cb8769e59d14285426b3170cc6a0611fcc2aee93da445` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
