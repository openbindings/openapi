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

With what commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` changes for these rules:

- what a body's type decides leaves the choice to `media` (OA32-021): Q32-031, Q32-187 to
  Q32-190 and Q32-282;
- `partMedia` makes no choice for a whole query (OA32-014): Q32-253;
- `deepObject` takes only an object (OA32-031): Q32-086 and Q32-193;
- `Accept` names an event stream under any status (OA31-105, OA32-021): Q32-279;
- an empty NDJSON line is no record (OA32-021): S32-065, S32-066 and S32-068;
- `failure` reads an error's event stream as one array of its events (OA32-039): S32-057,
  S32-058, S32-071 and S32-072;
- an expression sees an empty list as it is, and can call `$json` (OA31-047, OA31-052):
  Q32-295 and S32-082 to S32-085.

With what commit `f43ba8945510b22f8d8763b1099cefa2fb2a1741` changes, `filename` names the files
of a form (OA31-136): Q32-283.

With what commit `79130cf355601ad4c81618ae8cd0216c69da7e92` changes for these rules:

- a part whose type nobody chose cannot be sent (OA31-078): Q32-106 and Q32-253;
- `itemSchema` changes nothing where the kind frames no items (OA32-041): Q32-048, Q32-069,
  Q32-070, Q32-121 and Q32-208;
- `deepObject` takes only an object, so a declared array there needs no `arrayFormat`
  (OA32-031): Q32-191 and Q32-192.

The counts in `README.md` are those of the earlier commit.
Each vector is counted once, in the file `format.json` names for it. `README.md` is the
specification's own account of that corpus. Its relative references refer to the
specification's source repository, not to this folder.

The merged corpus of commit `833649e5e2aaa91ce619e25287154ac7b8e8533f` has 381 vectors. This copy lacks 87
of them and holds Q32-032, Q32-033 and Q32-099 in an older form, so a count of passes is one of this copy.

| File | SHA-256 |
| --- | --- |
| `README.md` | `f0e5277fcad8c3c2d4211cc028c4b319fd5a88358326ee28794ca7ec6b0dcce6` |
| `format.json` | `66de58c5a2a81ed91a0c8d064dec18c8017e6e26b301cff578b8972a43cf65f1` |
| `requests.json` | `bbd094ff1e585cb1749f2e505dd32de56a9384cd5821775fdd30bf45cee5e9d0` |
| `responses.json` | `34929d033da3d64161a575d3d5cc465daec6db5064419fad9c7eb26341014975` |
| `sequence-values.md` | `eb378872a74c5d1419082ab3113cecad98a34f54e92f07e47af2045afd68042e` |
