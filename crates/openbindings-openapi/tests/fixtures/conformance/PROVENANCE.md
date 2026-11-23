# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are unchanged copies of
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `b5467ff034070b77c91ad5ae5270da87b2dc476f` (branch `feat/openapi-kind`, 2026-11-23:
the candidate's third revision, whose rule numbers differ from those of `2e1e696`, with
rulings R3-1, R3-2 and R3-4 to R3-10 applied; R3-7 added Q288 to Q292, and R3-10 added Q293
and Q294). The
corpus is informative: where it and the defining document differ, the document governs. Its README's links are relative to its own folder in the specification
repository.

| File | SHA-256 |
| --- | --- |
| `README.md` | `345f1d170148ec72c8903d4e96fb6a873ba496c65cff6f6cd60dfeb6d5affb76` |
| `format.json` | `6e1da9717736a55dfeaf59c65a031f4deedfb2f2269061c42b677db86ecb6281` |
| `requests.json` | `12a79652a3e6e5f498a2d2c41076c9d5ab8e028ffa6f6e3b056ff71e95cee4e1` |
| `responses.json` | `61d5855494b2b399884b85abcdff1c0da93243ce0dd92b9b4e18b6140d20e064` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
