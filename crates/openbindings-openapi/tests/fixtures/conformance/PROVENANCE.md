# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` were initially copied from
the conformance corpus beside the OpenAPI 3.1 kind candidate,
`binding-specs/openapi-3.1/conformance/` in the OpenBindings specification repository, at
commit `60fa939e2f26872e4d43e680e979af225238651c` (branch `release/0.2`, 2026-12-02,
spec#195). That commit carries the third revision's vectors, which earlier copies took from
`737dc33` on `feat/openapi-kind`, with rulings R3-1, R3-2 and R3-4 to R3-13 applied and Q299
and Q300 pinning the job 14 review's two readings. spec#192 let `Accept` be `*/*` where a
target declares no response media and changed `format.json` alone. spec#195 made `text/json`
JSON media (Q301 to Q303, S099) and labels non-ASCII text sent under bare `text/plain`
`charset=utf-8` (Q233 changed, Q304 to Q306). The corpus is informative: where it
and the defining document differ, the document governs. Its README's links are relative
to its own folder in the specification repository.

The first adapter follow-up also takes Q135, Q310, Q311, Q312, Q314, Q315, Q317, Q318, Q319 in requests.json verbatim from spec commit e045514233b6c7ae33ef48f4fa8203b583168f23.

The first adapter follow-up also takes S100 in responses.json verbatim from spec commit e045514233b6c7ae33ef48f4fa8203b583168f23.

| File | SHA-256 |
| --- | --- |
| `README.md` | `fd39a5fd4d2b9e8cb0841a4d9320bd54fe8bc13f7945a839d46e91bb0838e8d7` |
| `format.json` | `c29cb13f905e7cf0fa092c23e2f095c4c8dce18cb284c4cf088902a56976f137` |
| `requests.json` | `5834692a14f8ea63080c1e7f8790bd3a67a4ce0c908f02b3d107f7d1e4d5e83d` |
| `responses.json` | `c1fd4b713d848ea80149a3a994cc7ffd8479595981d703a31197b2fe17feff13` |

`COVERAGE.txt` is this repository's own: the vectors this adapter does not pass, with the
class and reason `tests/conformance.rs` records for each. To update the corpus, copy the
four files from a newer specification commit, change the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test
conformance`, and review the change to `COVERAGE.txt`.
