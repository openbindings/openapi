"""Bodies made by Python's own writers. Run in this folder: python3 make.py

Each body has its Content-Type beside it, in a file ending in .type.
"""
from email import policy
from email.message import EmailMessage, Message
from email.mime.multipart import MIMEMultipart
from pathlib import Path
from urllib.parse import quote, urlencode

LINES = policy.HTTP  # CR LF, and no folding of long fields
FOLDS = policy.SMTP  # CR LF, and fields folded near 78 octets


def write(name, media, body):
    Path(f"{name}.body").write_bytes(body)
    Path(f"{name}.type").write_text(media + "\n")


def part(payload, media=None, name=None, filename=None, **more):
    made = Message()
    if name is not None:
        made.add_header("Content-Disposition", "form-data", name=name, **({"filename": filename} if filename is not None else {}))
    if media:
        made["Content-Type"] = media
    for field, value in more.items():
        made[field.replace("_", "-")] = value
    made.set_payload(payload)
    return made


def multipart(name, subtype, parts, policy=LINES, preamble=None, epilogue=None):
    whole = MIMEMultipart(subtype, boundary="=_python ' boundary?")
    whole.preamble, whole.epilogue = preamble, epilogue
    for each in parts:
        whole.attach(each)
    raw = whole.as_bytes(policy=policy)
    head, body = raw.split(b"\r\n\r\n", 1)
    write(name, f'multipart/{subtype}; boundary="=_python \' boundary?"', body)


write("python-urlencode", "application/x-www-form-urlencoded",
      urlencode([("note", "a b&c=d+%\r\né"), ("tag", "x"), ("tag", ""), ("empty", ""), ("n", 5)]).encode())
# RFC 3986 escapes, with a space as %20.
write("python-quote", "application/x-www-form-urlencoded",
      urlencode([("note", "a b*~"), ("tags", "x,y")], quote_via=quote).encode())
multipart("python-form", "form-data", [
    part("one\r\ntwo\r\n", name="note"),
    part("", name="empty"),
    part('{"n": 1.50}', "application/json", name="meta"),
    part("--=_python\r\n-- not it\r\n", "text/plain", name="file", filename="a b;c.txt"),
], preamble="Not a part.", epilogue="Nor is this.\r\n")
# add_header writes the name of a file outside ASCII as RFC 2231 says.
multipart("python-filename-star", "form-data",
          [part("x", "text/plain", name="file", filename=("utf-8", "", "naïve.txt"))])
multipart("python-folded", "form-data",
          [part("x", "text/plain", name="file", filename="a name that ends past the fold.txt")], policy=FOLDS)
multipart("python-filename-pieces", "form-data",
          [part("x", "text/plain", name="file", filename="a long name " * 8 + ".txt")], policy=FOLDS)
multipart("python-mixed", "mixed", [
    part('{"title":"Ä"}'.encode().decode("ascii", "surrogateescape"), "application/json"),
    part("<p>", "text/html", Content_Location="/page.html"),
    part("plain"),
])
# EmailMessage encodes octets in Base64 and says so.
message = EmailMessage(policy=FOLDS)
message.add_attachment(b"\x00\xff", maintype="application", subtype="octet-stream")
message.set_boundary("python")
write("python-base64", "multipart/mixed; boundary=python", message.as_bytes().split(b"\r\n\r\n", 1)[1])
