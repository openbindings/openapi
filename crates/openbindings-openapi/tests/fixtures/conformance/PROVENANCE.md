# Conformance corpus provenance

These files are those of `binding-specs/openapi-3.1/conformance/` at OpenBindings
specification commit `fb14d9f6d3464ad6b910a1fa493f456f8f3298ad`. `README.md` is
byte-identical. `requests.json`, `responses.json` and their counts in `format.json`
also hold these cases as commit `7bee7d77f8462086e1eadc085f7e297fb45df0d7` has them:

- a member map may take a part of the input (OA31-044): Q040, Q384, Q481, Q509 to Q517;
- a login is asked for where the call does not settle it (OA31-100): Q101, Q117, Q124,
  Q207, Q211, Q272, Q310, Q482, Q483, Q504 to Q508, Q518 to Q527 and Q543.

They hold these as commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has them:

- a patch document type beside another key leaves the choice to `media` (OA31-033): Q469
  and Q486;
- a `charset` on a JSON type is not compared with `responseMedia` (OA31-117): S143 and S144.

`format.json` has the text on `credentialSchemes` of commit
`833649e5e2aaa91ce619e25287154ac7b8e8533f`.

A case whose title or rule list alone changed for these rules has the later one. The counts
in `README.md` are those of the earlier commit.

The merged corpus of commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has 710 vectors. This copy lacks 88
of them and holds Q078, Q283, Q350, Q387 and Q410 in an older form, so a count of passes is one of this copy.

| File | SHA-256 |
| --- | --- |
| `README.md` | `bd64cce0042e53bfc3f543d9339fe584334922f435384aedf262a96ea5f43f31` |
| `format.json` | `2444af50bb3249ecb5beb4ab6f0bfd4b8dd912fdb084826754bab02e8fd3b398` |
| `requests.json` | `3d023ec2d0a5e7cc7e99a36490a1e55f98215b5a45c5369cf9b054c40bfc4172` |
| `responses.json` | `d0de91dac376c12fe35e50fa1a6b17eaa34d5f1ca3ca320a387fb86ce274d1c0` |
