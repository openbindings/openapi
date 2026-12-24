# Conformance corpus provenance

These files are those of `binding-specs/openapi-3.0/conformance/` at OpenBindings
specification commit `fb14d9f6d3464ad6b910a1fa493f456f8f3298ad`. `README.md` is
byte-identical. `requests.json`, `responses.json` and their counts in `format.json` also
hold later cases. `requests.json` holds Q30-090 and Q30-091 as commit `833649e5e2aaa91ce619e25287154ac7b8e8533f`
has them: a member map may take a part of the input (OA31-044). `responses.json` holds
S30-013 to S30-015 as that commit has them: `responseRecords` gives one value for each record or
event (OA31-137 to OA31-143).

`requests.json` holds Q30-061 and Q30-088 as commit `79130cf355601ad4c81618ae8cd0216c69da7e92` has them: a part
whose type nobody chose cannot be sent (OA31-078).

The merged corpus of commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has 106 vectors. This copy lacks 7
of them and holds Q30-008, Q30-034 and Q30-081 to Q30-084 in an older form, so a count of passes is one of this copy.

| File | SHA-256 |
| --- | --- |
| `README.md` | `2242545e64d276d76839d7d9241acd03581bb67f98f6cd6898906479309f76f9` |
| `format.json` | `0bb7f8862c448f077bd5b04e920bbc3310e4d26124a7857618b4bfffdb2a885a` |
| `requests.json` | `722f448b6144df428a99c5445b8d8c08129681c9ee73a993bf76e4b332325f66` |
| `responses.json` | `e0ab8c3e60d0f478de4077795e39575a71fe09028a2a96f025419853dbbef8b8` |
