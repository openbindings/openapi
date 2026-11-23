# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the delta conformance corpus beside the OpenAPI 3.0 kind candidate,
`binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository, at
commit `4ddf8ba80ed7519654ad6cdc608fa7de4ca1a03a` (branch `feat/openapi-kind`, 2026-11-23:
ruling R3-10 added Q30-043; the four files are byte-identical to those at `b5467ff`, since
ruling R3-11 changes no 3.0 vector), the same commit as the OpenAPI 3.1 corpus in
`../conformance/`. The corpus is informative:
where it and the defining document differ, the document governs. It is a delta: it covers
the differences the 3.0 kind states and a few ordinary calls, and the 3.1 corpus exercises
the incorporated rules. Its README's links are relative to its own folder in the
specification repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `dce109129aafd7245c2f4137362166066bba0bfab371f1fcf2accf4372b78c1d` |
| `format.json` | `0e630f175f3dac7c6822b31708cb0dcbd5e108ac0cac6363509898feed5a893b` |
| `requests.json` | `bd7d9e8b87694717c9acc348e6f22f5375faed13c6e0886422a5215d701f14ac` |
| `responses.json` | `bc85263404e8af0dc9ef5592ad3c6e637c70fdd166282af6351ae791481164b9` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. The runner reads each vector's
candidate identifier as this adapter's kind for the same OpenAPI line. To update the corpus,
copy the four files from a newer specification commit, change the commit and digests above,
run `CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
