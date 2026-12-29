# Request bodies made by other software

These bodies were not made by this project's writers, so they show whether the readers in
`src/form.rs` and `src/multipart.rs` follow the standards or only our own writers. A `.body`
file holds the octets, and the `.type` file beside it the `Content-Type`.

- `python-*`: Python 3.13.7, `python3 make.py`, with `urllib.parse` and `email`.
- `node-*`: Node 22.19.0, `node make.mjs`, with `URLSearchParams`, `FormData` and `Response`.
- `curl-*`: curl 8.7.1, `sh make-curl.sh`, received by a socket on this computer.

What each body means is stated in the tests, from the standards and from what the scripts put
in. It was not taken from what our readers gave.
