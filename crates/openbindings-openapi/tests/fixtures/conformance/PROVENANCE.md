# Conformance corpus provenance

These files are those of `binding-specs/openapi-3.1/conformance/` at OpenBindings
specification commit `fb14d9f6d3464ad6b910a1fa493f456f8f3298ad`. `README.md` and
`responses.json` are byte-identical. `requests.json`, and its count in `format.json`,
also take the cases that these later commits, not yet merged there, changed or added:

- `9e92b55e308872dd0ebe7a03df3578ed93f5ec10`, a member map may take a part of the input:
  Q040, Q384, Q509 to Q517.
- `68c51439adb20696381ebdd07cbe3ce5c9e1362e`, a login configured in part is never
  passed over: Q117, Q124, Q207, Q211, Q272, Q310, Q518 to Q527, and new titles for others.
- `aa66d6c72cd551fd0f15959642daeeb668da550a`: Q543, a value held for a scheme without a form counts too.

| File | SHA-256 |
| --- | --- |
| `README.md` | `bd64cce0042e53bfc3f543d9339fe584334922f435384aedf262a96ea5f43f31` |
| `format.json` | `5a8af4b33692582c7eb1f6e8186f55bdb96f1fca3c8b10f3c1c33e9d8ce78439` |
| `requests.json` | `3d0e36611d4183441200d0d2cf1414c25db12a92fdef4c270f90ce08da2942a2` |
| `responses.json` | `89a5bc38b1cd54357f7962fdbd04d8388b3c339e03070b9a63ab7400e988cfe4` |
