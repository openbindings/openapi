# Conformance corpus provenance

These files are those of `binding-specs/openapi-3.1/conformance/` at OpenBindings
specification commit `fb14d9f6d3464ad6b910a1fa493f456f8f3298ad`. `README.md` and
`responses.json` are byte-identical. `requests.json`, and its count in `format.json`,
also take the cases that these later commits, not yet merged there, changed or added:

- `9e92b55e308872dd0ebe7a03df3578ed93f5ec10`, a member map may take a part of the input:
  Q040, Q384, Q509 to Q517.

| File | SHA-256 |
| --- | --- |
| `README.md` | `bd64cce0042e53bfc3f543d9339fe584334922f435384aedf262a96ea5f43f31` |
| `format.json` | `cb00fab329dc44465179017124c3bc902c1143ef88001f185edecbae926273e8` |
| `requests.json` | `a3f5ddf9ce3ccc799a1279a28c83825284fb99955051598bd8a768c49d107714` |
| `responses.json` | `89a5bc38b1cd54357f7962fdbd04d8388b3c339e03070b9a63ab7400e988cfe4` |
