# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` were initially copied from
the delta conformance corpus beside the OpenAPI 3.0 kind candidate,
`binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository, at
commit `737dc334277365cc887d92769c6f59fea3e70d2f` (branch `feat/openapi-kind`, 2026-11-23:
ruling R3-10 added Q30-043, ruling R3-12 added Q30-044 and ruling R3-13 added Q30-045, and
the 3.0 kind incorporates the 3.1 kind as it stands at `3492a65`; the four files are
byte-identical to those at `3cb2f43`, since Q299 and Q300 change no 3.0 vector), the same commit as
the OpenAPI 3.1 corpus in `../conformance/`. The corpus is informative:
where it and the defining document differ, the document governs. It is a delta: it covers
the differences the 3.0 kind states and a few ordinary calls, and the 3.1 corpus exercises
the incorporated rules. Its README's links are relative to its own folder in the
specification repository.

The first adapter follow-up also takes Q30-047, Q30-048 in requests.json verbatim from spec commit e045514233b6c7ae33ef48f4fa8203b583168f23.

| File | SHA-256 |
| --- | --- |
| `README.md` | `91d8da5d1cabf78035612d72e16f726cf6ea7a0973e24b1fe8981ddeb395554f` |
| `format.json` | `7e83977ce4c52879271afd5cdb46d98c93e82ee91bfa2a902c93e1b16aeafb6c` |
| `requests.json` | `7136c8085e010276cdc5e62cd42f8c556bf8100ada0a73c51d6702fc382b8af9` |
| `responses.json` | `bc85263404e8af0dc9ef5592ad3c6e637c70fdd166282af6351ae791481164b9` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. The runner reads each vector's
candidate identifier as this adapter's kind for the same OpenAPI line. To update the corpus,
copy the four files from a newer specification commit, change the commit and digests above,
run `CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
