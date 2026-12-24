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
- `filename` names the files of a form (OA31-054, OA31-082, OA31-136): Q488 to Q502;
- an expression sees an empty list as it is (OA31-047, OA31-052): Q530, Q538 and S156.

Q480, which this copy lacks, is known to fail: a key that a literal pair of the Paths key writes is
no caller's credential, so the redirect that repeats it to another origin is followed. The
client counts it as an applied credential and stops there.

`format.json` has the text on `credentialSchemes` of commit
`833649e5e2aaa91ce619e25287154ac7b8e8533f`.

A case whose title or rule list alone changed for these rules has the later one. The counts
in `README.md` are those of the earlier commit.

The merged corpus of commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has 710 vectors. This copy lacks 69
of them and holds Q078, Q283, Q350, Q387 and Q410 in an older form, so a count of passes is one of this copy.

| File | SHA-256 |
| --- | --- |
| `README.md` | `bd64cce0042e53bfc3f543d9339fe584334922f435384aedf262a96ea5f43f31` |
| `format.json` | `9aee711524f55733f69bbb73d2af23d7b3a657ff792c60a8efe70f3872a7927a` |
| `requests.json` | `559e70897a1808c327f531fef61579f84d370a261d6336637f345531b5be93ab` |
| `responses.json` | `12280547b2ee46f82545efe18ec823d23f100a9b653f3c397155f7582c095fe3` |
