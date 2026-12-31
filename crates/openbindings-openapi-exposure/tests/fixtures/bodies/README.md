# Request bodies from independent clients

These fixtures check whether the form and multipart readers can decode bodies
written by other implementations. Each `.body` file contains the original
bytes. The matching `.type` file records the HTTP `Content-Type`.

- `python-*`: Python 3.13.7, `python3 make.py`, with `urllib.parse` and `email`.
- `node-*`: Node 22.19.0, `node make.mjs`, with `URLSearchParams`, `FormData` and `Response`.
- `curl-*`: curl 8.7.1, `sh make-curl.sh`, received by a socket on this computer.

The tests derive expected values from the standards and the scripts’ inputs,
independently of the readers in `src/form.rs` and `src/multipart.rs`.
