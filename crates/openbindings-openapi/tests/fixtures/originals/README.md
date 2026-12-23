# Publishers' originals

`tests/originals.rs` pulls these descriptions exactly as published and calls bindings the
pull offers. `SHA256SUMS` gives the digest of each file it was written against.

`petstore-3.1.json` is the Swagger Petstore description, unmodified, from
<https://petstore31.swagger.io/api/v31/openapi.json>. Its `info.license` is Apache 2.0, the
license in this repository's `LICENSE`.

The rest are not in the repository. To run their tests, put the exact files in one
directory under these names, check them there against `SHA256SUMS` with
`shasum -a 256 -c --ignore-missing`, and name the directory in `ORIGINALS`.

| File | Published at | Why it is not here |
| --- | --- | --- |
| `explore-3.0.json` | <https://data.opendatasoft.com/api/explore/v2.1/swagger.json> | Copyright Opendatasoft, with no license to redistribute |
| `digitraffic-3.0.json` | <https://tie.digitraffic.fi/swagger/openapi.json> | Its CC BY 4.0 notice is about the service's data; terms for the description itself are not stated |
| `github-3.0.json` | <https://github.com/github/rest-api-description>, `descriptions/api.github.com/api.github.com.json` | 14.6 MB |
| `github-3.1.json` | The same repository, `descriptions-next/api.github.com/api.github.com.json` | 14.7 MB |
| `frankfurter-3.1.json` | <https://api.frankfurter.dev/v2/openapi.json> | MIT, but the file does not carry the copyright notice MIT requires with a copy |

Publishers revise these files in place. A test stops when a file's size differs, because its
expected requests were worked out from the recorded revision.
