# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the delta conformance corpus beside the OpenAPI 3.0 kind candidate,
`binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository, at
commit `34ce347015c51269eb9e0086f5ee6d9d239faab3` (branch `feat/openapi-kind`, 2026-11-23:
ruling R3-10 added Q30-043 and ruling R3-12 added Q30-044; the four files are
byte-identical to those at `36712a7`, since Q297 changes no 3.0 vector), the same commit as
the OpenAPI 3.1 corpus in `../conformance/`. The corpus is informative:
where it and the defining document differ, the document governs. It is a delta: it covers
the differences the 3.0 kind states and a few ordinary calls, and the 3.1 corpus exercises
the incorporated rules. Its README's links are relative to its own folder in the
specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `fc20031bc20acffa6eebd9a0de6a710c1bc34b498589f79d06008607a9b38d6d` |
| `format.json` | `65d05d29fe38d4f8088e989d3dc51d36fa4b6827e7427ea78380baa26c9966eb` |
| `requests.json` | `972461be9667a8ca032f8355dccdba4d8b97ef0f3abeccf136013163bd80a2f0` |
| `responses.json` | `bc85263404e8af0dc9ef5592ad3c6e637c70fdd166282af6351ae791481164b9` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. The runner reads each vector's
candidate identifier as this adapter's kind for the same OpenAPI line. To update the corpus,
copy the four files from a newer specification commit, change the commit and digests above,
run `CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
