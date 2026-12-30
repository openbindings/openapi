#!/bin/sh
# Bodies made by curl. Run in this folder: sh make-curl.sh
# A listener in Python keeps the one request that curl sends to it.
set -e
printf '\000\377\r\n--\r\n' > upload.bin
receive() {
  name=$1; shift
  python3 - "$name" "$@" <<'PY'
import socket, subprocess, sys
name, arguments = sys.argv[1], sys.argv[2:]
server = socket.create_server(("127.0.0.1", 0))
curl = subprocess.Popen(["curl", "-s", "-H", "Expect:", *arguments, f"http://127.0.0.1:{server.getsockname()[1]}/"], stdout=subprocess.DEVNULL)
peer, _ = server.accept()
raw = b""
while b"\r\n\r\n" not in raw:
    raw += peer.recv(65536)
head, body = raw.split(b"\r\n\r\n", 1)
fields = dict(line.split(": ", 1) for line in head.decode().split("\r\n")[1:])
while len(body) < int(fields["Content-Length"]):
    body += peer.recv(65536)
peer.sendall(b"HTTP/1.1 204 No Content\r\n\r\n")
peer.close()
curl.wait()
open(f"{name}.body", "wb").write(body)
open(f"{name}.type", "w").write(fields["Content-Type"] + "\n")
PY
}
receive curl-form --form-string 'note=one;two' -F 'meta={"n":1};type=application/json' -F 'file=@upload.bin;filename=a"b\c.bin' -F 'text=@upload.bin;type=application/x-thing'
receive curl-urlencode --data-urlencode 'note=a b&c+é' --data-urlencode 'tag=x' -d 'tag='
rm upload.bin
