# Conformance corpus provenance

These files are those of `binding-specs/openapi-3.0/conformance/` at OpenBindings
specification commit `fb14d9f6d3464ad6b910a1fa493f456f8f3298ad`. `README.md` is
byte-identical. `requests.json`, `responses.json` and their counts in `format.json` also
hold later cases. `requests.json` holds Q30-090 and Q30-091 as commit `833649e5e2aaa91ce619e25287154ac7b8e8533f`
has them: a member map may take a part of the input (OA31-044). `responses.json` holds
S30-013 to S30-015 as that commit has them: `responseRecords` gives one value for each record or
event (OA31-137 to OA31-143).

It holds Q30-061 and Q30-088 as commit `79130cf355601ad4c81618ae8cd0216c69da7e92` has them: a part
whose type nobody chose cannot be sent (OA31-078). It also has these from that commit:

- an operation without `responses` is called (OA30-009): Q30-008, Q30-085 and Q30-086;
- a `type` array leaves a multipart member without a default and stops nothing else (OA30-017):
  Q30-034, Q30-081 to Q30-084, Q30-087 and Q30-089.

The merged corpus of commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has 106 vectors. This copy lacks 3
of them, so a count of passes is one of this copy.

| File | SHA-256 |
| --- | --- |
| `README.md` | `2242545e64d276d76839d7d9241acd03581bb67f98f6cd6898906479309f76f9` |
| `format.json` | `84923bb77c781b649add2b7123d99f3aa5740abdaf529668db0396852b008af8` |
| `requests.json` | `86140c923ebf5e7c93416bb6cd75cbbcc0741e4a4feaefca13c25b6a44756812` |
| `responses.json` | `e0ab8c3e60d0f478de4077795e39575a71fe09028a2a96f025419853dbbef8b8` |
