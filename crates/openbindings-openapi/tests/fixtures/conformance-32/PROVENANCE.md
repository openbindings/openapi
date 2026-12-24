# Conformance corpus provenance

These files are those of `binding-specs/openapi-3.2/conformance/` at OpenBindings
specification commit `fb14d9f6d3464ad6b910a1fa493f456f8f3298ad`, with what commit
`7bee7d77f8462086e1eadc085f7e297fb45df0d7` changes for four rules:

- each record or event is the value itself (OA32-034, OA32-039): the vectors of
  `responses.json` this folder held, S32-067, S32-069, S32-070 and S32-073 to S32-078, and
  the wording of the other files;
- a login is asked for where the call does not settle it (OA31-100, OA32-023, OA32-033):
  Q32-038, Q32-165 to Q32-169, Q32-180, Q32-181, Q32-194, Q32-195, Q32-219, Q32-275,
  Q32-281, Q32-287 and Q32-288;
- a member map may take a part of the input (OA31-044): Q32-289 to Q32-294;
- text as a whole query is allowed (OA32-014), which this adapter does not send yet:
  Q32-023, whose former expectation is withdrawn.

The counts in `README.md` are those of the earlier commit.
Each vector is counted once, in the file `format.json` names for it. `README.md` is the
specification's own account of that corpus. Its relative references refer to the
specification's source repository, not to this folder.

| File | SHA-256 |
| --- | --- |
| `README.md` | `f0e5277fcad8c3c2d4211cc028c4b319fd5a88358326ee28794ca7ec6b0dcce6` |
| `format.json` | `d3844c627fc2b81cc66137d6f5c3bc4d26c4c216e4736489dcdbed38c2547b9d` |
| `requests.json` | `7712017ad870ca394da6a8bcd47bda1dc394678f489d43243634d7f5f36503b4` |
| `responses.json` | `4212b3d2110458d3b4758b7556d660c57c000297809e708a9551519e90bfce6f` |
| `sequence-values.md` | `eb378872a74c5d1419082ab3113cecad98a34f54e92f07e47af2045afd68042e` |
