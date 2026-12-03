# Conformance corpus provenance

`README.md`, `format.json`, `requests.json` and `responses.json` are direct copies
from `binding-specs/openapi-3.0/conformance/` in the OpenBindings specification repository,
branch `release/0.2`, commit `58b009c6503543e6e9529aa64a9f9580d684046a` (spec#204).
The corpus is informative. Where it and the defining document differ, the document governs.
The README links are relative to the corpus folder in the specification repository.

The 3.0 corpus is a delta. The 3.1 corpus exercises the incorporated rules.

| File | SHA-256 |
| --- | --- |
| `README.md` | `420f9abb7b79f1647bc05546cd40d0826bdf92b86dff9af7933a8423869f944d` |
| `format.json` | `adaea647d1fa28cc1ec7310479cd27df537d15795b79990e61916e587dcbdbac` |
| `requests.json` | `1cfd3ed639ff947830faf74df5763dbecd03dda9cfff639bd6d9a692d46408b2` |
| `responses.json` | `427e169d6506ae3cd0898940f1eced5afc956463b2cb1c356e17d853fd82721e` |

`COVERAGE.txt` records this adapter's results. To update the corpus, copy the four
files from a newer specification commit, record the commit and digests above, run
`CONFORMANCE_BLESS=1 cargo test --locked --offline -p openbindings-openapi --test conformance`,
and review the change to `COVERAGE.txt`.
