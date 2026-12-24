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
- a `charset` on a JSON type is not compared with `responseMedia` (OA31-117): S143 and S144;
- a redirect back at the destination origin that repeats the key is followed (OA31-113): Q479;
- a key that the Paths key writes is no caller's credential (OA31-113): Q480;
- a part whose type nobody chose cannot be sent (OA31-078): Q078, Q350, Q387 and Q410;
- a part goes without a header its Encoding Object requires (OA31-083): Q283;
- `filename` names the files of a form (OA31-054, OA31-082, OA31-136): Q488 to Q502;
- `responseRecords` gives one value for each record or event (OA31-137 to OA31-143): Q503,
  S125 to S142, S147 to S155 and S157 to S164;
- an expression sees an empty list as it is (OA31-047, OA31-052): Q530, Q538 and S156.

`format.json` has the text on `credentialSchemes` of commit
`833649e5e2aaa91ce619e25287154ac7b8e8533f`.

A case whose title or rule list alone changed for these rules has the later one. The counts
in `README.md` are those of the earlier commit.

The merged corpus of commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has 710 vectors. This copy lacks 32
of them, so a count of passes is one of this copy.

| File | SHA-256 |
| --- | --- |
| `README.md` | `bd64cce0042e53bfc3f543d9339fe584334922f435384aedf262a96ea5f43f31` |
| `format.json` | `39fa529c1fe355ef24487d34ad91c30a5e2d344e5a14579dc6b2f1df539c5086` |
| `requests.json` | `160714584715e6d30cacf6b9a27b3fe003b4e5ecdcf37dc88a99a1f91ffc0099` |
| `responses.json` | `879cfe7f11698ed780418ff2200e7af417f483f2c52d5caf6633816c32bcf0fe` |
